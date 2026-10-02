//! Local cache of complete SOP instances retrieved from slow archives
//! (plan-50).
//!
//! Every retrieval of a cached connection goes through
//! [`CachingBackend`](crate::backend::caching_backend::CachingBackend), which
//! asks this store first and files what the archive delivers. The store holds
//! **only complete objects** — anything read with a `stop_tag` is never
//! written, because a header must never later be handed out as the object.
//!
//! Layout under the cache root (`config::cache_dir()` unless overridden):
//!
//! ```text
//! instances/
//!   instance_cache.db        index (SQLite) — never holds pixel data
//!   blobs/ab/cd/<sha256>.dcm one Part-10 file per instance
//!   tmp/                     in-progress writes
//! ```
//!
//! Blob names are `sha256(archive_key + "\0" + sop_uid)`, so no UID ever
//! appears in a file name. Rows are scoped by
//! [`archive_key`](crate::sqlite_cache::archive_key), like every other
//! app-level cache.
//!
//! Like those, every operation is best-effort: a broken cache degrades to
//! "fetch from the archive, keep nothing" with a `warn!`, it never fails a
//! retrieval.

mod maintenance;
mod read;
mod schema;
mod write;

#[cfg(test)]
pub(crate) mod tests;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

pub use maintenance::InstanceCacheStats;
pub use read::CachedEntry;
pub(crate) use write::EntryMeta;

/// Generation of the stored format. Bump to invalidate every stored entry: a
/// row from another generation is ignored on read and swept at startup.
pub const INSTANCE_CACHE_GEN: i64 = 1;

/// Default size limit, GB.
pub const DEFAULT_GB: u32 = 20;
/// Default retention, days since last access.
pub const DEFAULT_RETENTION_DAYS: u32 = 30;
/// Longest retention allowed: there is no "keep forever" — the cache holds
/// patient data (plan-50 §7).
pub const MAX_RETENTION_DAYS: u32 = 365;
/// Entries accessed this recently are never evicted: a caller may have just
/// been handed a cache path and be about to open it (plan-50 §4.6).
pub const GRACE_SECS: i64 = 15 * 60;
/// Eviction by size goes down to this share of the limit, so it is not
/// re-triggered by the very next write.
const EVICT_TARGET_PERCENT: u64 = 90;

/// The size and retention bounds the store enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_bytes: u64,
    pub retention_days: u32,
}

impl Limits {
    pub fn new(gb: u32, retention_days: u32) -> Self {
        Self {
            max_bytes: u64::from(gb.max(1)) * 1024 * 1024 * 1024,
            retention_days: retention_days.clamp(1, MAX_RETENTION_DAYS),
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::new(DEFAULT_GB, DEFAULT_RETENTION_DAYS)
    }
}

/// Handle to one instance store. Cheap to clone; clones share the writer
/// thread and the in-memory bookkeeping.
#[derive(Clone)]
pub struct InstanceCache {
    inner: Arc<Inner>,
}

struct Inner {
    /// `<cache root>/instances`.
    dir: PathBuf,
    limits: Mutex<Limits>,
    /// Cleared when caching is switched off: writes still queued are dropped
    /// by the writer instead of landing after the store was emptied.
    accepting: AtomicBool,
    /// Archives whose per-connection switch went off while tabs with a
    /// decorator may still be open; their writes are dropped.
    revoked: Mutex<HashSet<String>>,
    /// The writer thread's queue, spawned on first use.
    writer: OnceLock<SyncSender<write::WriteJob>>,
    /// When each `(archive_key, series_uid)` last had its `last_access`
    /// written, so a cache hit per slice does not become a write per slice.
    touched: Mutex<HashMap<(String, String), Instant>>,
    /// Running total of stored bytes; `None` until first measured.
    total_bytes: Mutex<Option<u64>>,
}

impl InstanceCache {
    /// A store rooted at `cache_root` (the `instances/` directory is created
    /// beneath it on first write).
    pub fn at(cache_root: &Path, limits: Limits) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir: cache_root.join("instances"),
                limits: Mutex::new(limits),
                accepting: AtomicBool::new(true),
                revoked: Mutex::new(HashSet::new()),
                writer: OnceLock::new(),
                touched: Mutex::new(HashMap::new()),
                total_bytes: Mutex::new(None),
            }),
        }
    }

    /// The directory holding the index and the blobs.
    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    fn db_path(&self) -> PathBuf {
        self.inner.dir.join("instance_cache.db")
    }

    fn blobs_dir(&self) -> PathBuf {
        self.inner.dir.join("blobs")
    }

    fn tmp_dir(&self) -> PathBuf {
        self.inner.dir.join("tmp")
    }

    pub fn limits(&self) -> Limits {
        *lock(&self.inner.limits)
    }

    pub fn set_limits(&self, limits: Limits) {
        *lock(&self.inner.limits) = limits;
    }

    /// Whether a write for `archive_key` would currently be kept.
    fn accepts(&self, archive_key: &str) -> bool {
        self.inner.accepting.load(Ordering::Relaxed)
            && !lock(&self.inner.revoked).contains(archive_key)
    }

    /// Stop (or resume) keeping one archive's instances. Writes already queued
    /// for it are dropped by the writer.
    pub fn set_archive_enabled(&self, archive_key: &str, enabled: bool) {
        let mut revoked = lock(&self.inner.revoked);
        if enabled {
            revoked.remove(archive_key);
        } else {
            revoked.insert(archive_key.to_owned());
        }
    }
}

/// Lock a mutex, recovering the data of a poisoned one: everything guarded
/// here is plain bookkeeping that stays valid after a panic elsewhere.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Log a cache failure without propagating it.
fn soft_fail(op: &str, e: impl std::fmt::Display) {
    crate::sqlite_cache::soft_fail("instance_cache", op, e);
}

/// The blob path of one instance, relative to `blobs/`:
/// `ab/cd/<sha256 hex>.dcm`.
fn blob_rel_path(archive_key: &str, sop_uid: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(archive_key.as_bytes());
    hasher.update([0u8]);
    hasher.update(sop_uid.as_bytes());
    let hex = hex::encode(hasher.finalize());
    format!("{}/{}/{hex}.dcm", &hex[0..2], &hex[2..4])
}

// ---------------------------------------------------------------------------
// The process-wide store
// ---------------------------------------------------------------------------

/// The store the app uses, `Some` only while the global switch is on.
static GLOBAL: Mutex<Option<InstanceCache>> = Mutex::new(None);

/// The configured cache root: the override from Settings, or
/// [`config::cache_dir`](crate::config::cache_dir).
pub fn cache_root(dir_override: Option<&str>) -> PathBuf {
    dir_override
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(crate::config::cache_dir)
}

/// Apply the global settings: switch the process-wide store on or off, point
/// it at `root`, and update its bounds. Called at startup and whenever
/// Settings are saved.
///
/// Switching off (or moving the store) stops the old handle from accepting
/// writes, so a tab that still holds a decorator stores nothing more. Deleting
/// what the old store holds is the caller's job.
pub fn configure(enabled: bool, root: &Path, limits: Limits) {
    let mut global = lock(&GLOBAL);
    let reuse = global
        .as_ref()
        .is_some_and(|c| enabled && c.dir() == root.join("instances"));
    if reuse {
        if let Some(c) = global.as_ref() {
            c.set_limits(limits);
        }
        return;
    }
    if let Some(old) = global.take() {
        old.inner.accepting.store(false, Ordering::Relaxed);
    }
    if enabled {
        *global = Some(InstanceCache::at(root, limits));
    }
}

/// The process-wide store, if caching is switched on globally.
pub fn global() -> Option<InstanceCache> {
    lock(&GLOBAL).clone()
}
