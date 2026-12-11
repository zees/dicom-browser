//! Where the filesystem backend keeps its indexes: one SQLite file per root
//! (plan-84 §2), under `cache_dir()/fs_index/`.
//!
//! A root's file is named by a hash of its [`fs_archive_key`], the same
//! identity every other app cache scopes by, so deleting a saved connection
//! (which forgets that key) can delete the index too. Each file has a `meta`
//! row naming its root and when it was last opened, which the retention sweep
//! reads.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use log::{info, warn};
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::sqlite_cache::fs_archive_key;

/// An index not opened for this long is deleted by [`sweep`]. Same window the
/// shared index used for its per-root eviction.
pub const MAX_AGE_SECS: i64 = 90 * 24 * 60 * 60;

/// The shared index of earlier versions, in `config_dir()`.
const LEGACY_DB: &str = "filesystem_cache.db";

/// Name prefix of the temp folders zip archives are extracted to
/// (`app::zip_extract`). Their index is useless once the folder is gone.
const ZIP_ROOT_PREFIX: &str = "dicom-browser-zip-";

/// SQLite's companion files of a database.
const SIDECARS: [&str; 2] = ["-wal", "-shm"];

/// The directory holding every root's index.
pub fn index_dir() -> PathBuf {
    crate::config::cache_dir().join("fs_index")
}

/// The index file of the filesystem root `address`.
pub fn index_path_for_root(address: &str) -> PathBuf {
    index_path_in(&index_dir(), &fs_archive_key(address))
}

fn index_path_in(dir: &Path, archive_key: &str) -> PathBuf {
    let hash = Sha256::digest(archive_key.as_bytes());
    let name: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
    dir.join(format!("{name}.db"))
}

/// Delete the index of the archive `archive_key` (an [`archive_key`] of any
/// connection kind; only `fs:` keys have one). Returns whether a file was
/// removed.
///
/// [`archive_key`]: crate::sqlite_cache::archive_key
pub fn forget(archive_key: &str) -> bool {
    archive_key.starts_with("fs:") && remove_index(&index_path_in(&index_dir(), archive_key))
}

/// Number and total size of the index files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexStats {
    pub files: usize,
    pub bytes: u64,
}

pub fn stats() -> IndexStats {
    stats_in(&index_dir())
}

fn stats_in(dir: &Path) -> IndexStats {
    let mut stats = IndexStats::default();
    for db in index_files_in(dir) {
        stats.files += 1;
        stats.bytes += crate::sqlite_cache::db_disk_bytes(&db);
    }
    stats
}

/// Delete every index. A folder that is open rescans on its next query; an
/// index held open right now (on Windows) stays and is reported as kept.
/// Returns how many were deleted.
pub fn clear_all() -> usize {
    clear_all_in(&index_dir())
}

fn clear_all_in(dir: &Path) -> usize {
    index_files_in(dir)
        .into_iter()
        .filter(|db| remove_index(db))
        .count()
}

/// Startup maintenance: delete indexes not opened within [`MAX_AGE_SECS`] and
/// those of zip temp folders that no longer exist, and the shared index of
/// earlier versions (it is never read again; every folder rescans into its
/// own file once).
///
/// A root that merely is not reachable (an unmounted share) keeps its index
/// until it ages out: rebuilding it is the expensive part.
pub fn sweep() {
    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let removed = sweep_in(&index_dir(), now, MAX_AGE_SECS);
    if removed > 0 {
        info!("[FS] index sweep: removed {removed} index file(s)");
    }
    remove_legacy_in(&crate::config::config_dir());
}

fn sweep_in(dir: &Path, now: i64, max_age_secs: i64) -> usize {
    let mut removed = 0;
    for db in index_files_in(dir) {
        let meta = read_meta(&db);
        let last_opened = meta
            .as_ref()
            .map(|(_, at)| *at)
            .or_else(|| file_mtime_secs(&db))
            .unwrap_or(now);
        let stale = last_opened < now - max_age_secs;
        let orphaned_zip = meta.as_ref().is_some_and(|(root, _)| {
            let root = Path::new(root);
            root.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(ZIP_ROOT_PREFIX))
                && !root.exists()
        });
        if (stale || orphaned_zip) && remove_index(&db) {
            removed += 1;
        }
    }
    removed
}

fn remove_legacy_in(config_dir: &Path) {
    let legacy = config_dir.join(LEGACY_DB);
    if legacy.exists() && remove_index(&legacy) {
        info!(
            "[FS] removed the shared index of earlier versions ({}); folders rescan into {}",
            legacy.display(),
            index_dir().display()
        );
    }
}

/// `(root_path, last_opened_at)` of an index, or `None` when it has no `meta`
/// row (never stamped) or cannot be read.
fn read_meta(db: &Path) -> Option<(String, i64)> {
    let conn = Connection::open(db).ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(500));
    conn.query_row(
        "SELECT root_path, last_opened_at FROM meta WHERE id = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .ok()
    .flatten()
}

fn file_mtime_secs(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64)
}

/// The `*.db` files directly in `dir` (none when it does not exist).
fn index_files_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "db"))
        .collect()
}

/// Delete a database and its sidecars. Returns whether the database file is
/// gone. A file held open (Windows) stays, logged; the next sweep retries.
fn remove_index(db: &Path) -> bool {
    let mut ok = true;
    for suffix in std::iter::once("").chain(SIDECARS) {
        let mut p = db.as_os_str().to_owned();
        p.push(suffix);
        let p = PathBuf::from(p);
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                warn!("[FS] cannot delete index file {}: {e}", p.display());
                ok = false;
            }
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir() -> TempDir {
        let dir = std::env::temp_dir().join(format!("dcmb-idx-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    /// An index with a `meta` row, as a scan leaves it.
    fn make_index(path: &Path, root: &str, last_opened: i64) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (id INTEGER PRIMARY KEY, root_path TEXT NOT NULL, \
             created_at INTEGER NOT NULL, last_opened_at INTEGER NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO meta VALUES (1, ?1, ?2, ?2)",
            rusqlite::params![root, last_opened],
        )
        .unwrap();
    }

    #[test]
    fn two_roots_get_two_files_and_one_root_one_file() {
        let dir = temp_dir();
        let a = index_path_in(&dir.0, "fs:/data/a");
        let b = index_path_in(&dir.0, "fs:/data/b");
        assert_ne!(a, b);
        assert_eq!(a, index_path_in(&dir.0, "fs:/data/a"));
        // Nested roots are separate indexes (plan-84: accepted duplication).
        assert_ne!(a, index_path_in(&dir.0, "fs:/data/a/sub"));
        assert_eq!(a.parent(), Some(dir.0.as_path()));
    }

    #[test]
    fn sweep_removes_stale_and_orphaned_zip_indexes_only() {
        let dir = temp_dir();
        let now = 1_000_000_000;
        let fresh = dir.0.join("fresh.db");
        let stale = dir.0.join("stale.db");
        let zip_gone = dir.0.join("zip.db");
        let zip_here_root = dir.0.join(format!("{ZIP_ROOT_PREFIX}present"));
        std::fs::create_dir_all(&zip_here_root).unwrap();
        let zip_here = dir.0.join("zip_here.db");
        make_index(&fresh, "/data/fresh", now - 10);
        make_index(&stale, "/data/stale", now - MAX_AGE_SECS - 1);
        make_index(
            &zip_gone,
            &dir.0
                .join(format!("{ZIP_ROOT_PREFIX}gone"))
                .to_string_lossy(),
            now,
        );
        make_index(&zip_here, &zip_here_root.to_string_lossy(), now);

        assert_eq!(sweep_in(&dir.0, now, MAX_AGE_SECS), 2);
        assert!(fresh.exists());
        assert!(zip_here.exists());
        assert!(!stale.exists());
        assert!(!zip_gone.exists());
    }

    #[test]
    fn an_offline_root_keeps_its_index_until_it_ages_out() {
        let dir = temp_dir();
        let now = 1_000_000_000;
        let db = dir.0.join("offline.db");
        make_index(&db, "/no/such/share", now - 5);
        assert_eq!(sweep_in(&dir.0, now, MAX_AGE_SECS), 0);
        assert!(db.exists());
    }

    #[test]
    fn stats_and_clear_cover_every_index_with_its_sidecars() {
        let dir = temp_dir();
        make_index(&dir.0.join("a.db"), "/a", 1);
        make_index(&dir.0.join("b.db"), "/b", 1);
        std::fs::write(dir.0.join("b.db-wal"), b"x").unwrap();
        std::fs::write(dir.0.join("notes.txt"), b"not an index").unwrap();
        let stats = stats_in(&dir.0);
        assert_eq!(stats.files, 2);
        assert!(stats.bytes > 0);
        assert_eq!(clear_all_in(&dir.0), 2);
        assert_eq!(stats_in(&dir.0), IndexStats::default());
        assert!(!dir.0.join("b.db-wal").exists());
        assert!(dir.0.join("notes.txt").exists());
    }

    #[test]
    fn legacy_shared_index_is_removed_with_its_sidecars() {
        let dir = temp_dir();
        for name in [
            LEGACY_DB,
            "filesystem_cache.db-wal",
            "filesystem_cache.db-shm",
        ] {
            std::fs::write(dir.0.join(name), b"x").unwrap();
        }
        std::fs::write(dir.0.join("connections.toml"), b"keep").unwrap();
        remove_legacy_in(&dir.0);
        assert!(!dir.0.join(LEGACY_DB).exists());
        assert!(!dir.0.join("filesystem_cache.db-wal").exists());
        assert!(dir.0.join("connections.toml").exists());
    }
}
