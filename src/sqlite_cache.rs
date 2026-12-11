//! Shared plumbing for the app-level SQLite caches.
//!
//! Two stores sit *above* the [`DicomBackend`](crate::backend::DicomBackend)
//! trait and cache what an archive told us, scoped by which archive said it:
//! [`preview_cache`](crate::preview_cache) (series thumbnails, plan-31) and
//! [`rt_bundle_cache`](crate::rt_bundle_cache) (RT discovery metadata,
//! plan-37). Neither has anything to do with the filesystem backend's own
//! `filesystem_cache.db` index.
//!
//! What they share lives here: the connection identity that scopes every row,
//! the open/configure dance, and the "a broken cache degrades to no cache"
//! failure policy. Keeping one copy of it means the two stores cannot drift
//! apart on WAL settings or on what counts as the same archive.

use std::path::Path;

use log::warn;
use rusqlite::Connection as SqliteConnection;

use crate::config::Connection;

/// Stable identity of an archive, used to scope every cached row.
///
/// Keyed per archive rather than by DICOM UID alone because anonymisers do
/// reuse UIDs across datasets — two archives may legitimately hold different
/// content under the same series or SOP Instance UID. It also keeps a cached
/// row honest as a *retrieval address*: the study/series coordinates in it are
/// only meaningful inside the archive they were read from.
///
/// This is the identity of the **archive**, not of the saved connection
/// record: two connections aimed at the same server (one with a JWT, one
/// without; C-GET versus C-MOVE) share a key, because credentials and
/// retrieval method change how an object is fetched, never what it contains.
/// Renaming a connection therefore does not orphan its cache.
///
/// Normalisation matters: two spellings of the same server must not split the
/// cache, so the address is lowercased and stripped of a trailing slash. For
/// DIMSE the called AE title is part of the address (`AET@host:port`), so two
/// AE roots on one host stay separate — at the price of two AE titles that
/// differ only in case colliding, which no real deployment does.
pub fn archive_key(connection: &Connection) -> String {
    fn norm(address: &str) -> String {
        address.trim().trim_end_matches('/').to_lowercase()
    }
    match connection {
        Connection::Dimse(c) => format!("dimse:{}", norm(&c.address)),
        Connection::DicomWeb(c) => format!("web:{}", norm(&c.address)),
        Connection::Fhir(c) => format!("fhir:{}", norm(&c.address)),
        Connection::FileSystem(c) => fs_archive_key(&c.address),
    }
}

/// [`archive_key`] of a filesystem root, from its path alone.
///
/// Filesystem roots are compared as paths: canonicalise when the root still
/// exists so `/data/dicom` and `/data/./dicom` (or an 8.3 short name and its
/// long form) share a key, and fall back to the raw string when it does not.
/// Compute it while the folder exists if it must match later: a deleted
/// folder no longer canonicalises.
pub fn fs_archive_key(address: &str) -> String {
    let raw = address.trim();
    let canonical = std::fs::canonicalize(raw)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| raw.to_owned());
    #[cfg(windows)]
    let canonical = canonical.to_lowercase();
    format!("fs:{}", canonical.trim_end_matches(['/', '\\']))
}

/// Open (creating if needed) a cache database and apply `init_sql` to it.
///
/// WAL plus a busy timeout, for the same reason the filesystem index uses
/// them: several workers write concurrently and must wait for the single
/// writer rather than fail with `SQLITE_BUSY`.
pub(crate) fn open_cache_db(db_path: &Path, init_sql: &str) -> Result<SqliteConnection, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create cache directory: {e}"))?;
    }
    let conn = SqliteConnection::open(db_path).map_err(|e| format!("cannot open cache DB: {e}"))?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;",
    )
    .map_err(|e| format!("cannot configure cache DB: {e}"))?;
    conn.execute_batch(init_sql)
        .map_err(|e| format!("cannot init cache schema: {e}"))?;
    Ok(conn)
}

/// Bytes a cache occupies: the main file plus the WAL, which can hold a
/// meaningful share of recent writes.
pub(crate) fn db_disk_bytes(db_path: &Path) -> u64 {
    let mut total = 0;
    for suffix in ["", "-wal", "-shm"] {
        let mut p = db_path.to_path_buf().into_os_string();
        p.push(suffix);
        if let Ok(meta) = std::fs::metadata(std::path::PathBuf::from(p)) {
            total += meta.len();
        }
    }
    total
}

/// Seconds since the Unix epoch, saturating at 0 on a clock before 1970.
pub(crate) fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Log a cache failure without propagating it: a broken cache degrades to
/// "fetch everything", it never blocks a view.
pub(crate) fn soft_fail(store: &str, op: &str, e: impl std::fmt::Display) {
    warn!("[{store}] {op} failed (non-fatal): {e}");
}
