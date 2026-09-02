use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once, mpsc};

use rusqlite::params;
use walkdir::WalkDir;

use dicom_object::DefaultDicomObject;

use log::{debug, info, trace, warn};

use super::db::{
    ROOT_MAX_AGE_SECS, close_db_connection, evict_stale_roots, insert_instance, load_all_for_root,
    load_file_mtimes_for_root, migrate_db_schema, open_db, recover_db_after_unclean_shutdown,
    stamp_root, store_references,
};
use super::parser::{InstanceRecord, ParsedInstance, file_mtime, now_unix, parse_dicom_file};
use crate::backend::{BackendError, QueryCancel};
use crate::config::{FileSystemConfig, StoreLayout};

// ---------------------------------------------------------------------------
// Backend struct
// ---------------------------------------------------------------------------

/// Normalize path separators to the OS-native separator.
/// On Windows this replaces `/` with `\` so that paths derived from a
/// forward-slash config address and paths produced by `WalkDir` are identical.
/// Reachable from `backend_impl.rs`, outside the `scan` module.
#[cfg(windows)]
pub(super) fn normalize_path_sep(s: String) -> String {
    s.replace('/', "\\")
}

#[cfg(not(windows))]
pub(super) fn normalize_path_sep(s: String) -> String {
    s
}

/// Check that the path configured in `config` exists and is a directory.
pub fn echo(config: &FileSystemConfig) -> Result<String, String> {
    let path = std::path::Path::new(&config.address);
    if path.is_dir() {
        Ok("Directory exists".to_owned())
    } else if path.exists() {
        Err("Path exists but is not a directory".to_owned())
    } else {
        Err("Path does not exist".to_owned())
    }
}

pub struct FilesystemBackend {
    // Fields are `pub(super)` (visible throughout `backend::filesystem`) so that
    // `backend_impl.rs`, `references.rs`, and `delete_impl.rs` — sibling child
    // modules of `filesystem`, not descendants of `scan` — can read them.
    pub(super) root_path: PathBuf,
    pub(super) db_path: PathBuf,
    /// Folder layout used when storing into this root (plan-34).
    pub(super) store_layout: StoreLayout,
    /// Guards the one-time schema maintenance pass (`migrate_db_schema`): it
    /// runs on the first backend call — always a worker thread — so per-call
    /// connection opens stay cheap and the UI thread never pays for ANALYZE.
    pub(super) schema_init: Once,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct FsScanProgress {
    pub(super) processed: usize,
    pub(super) total: usize,
    pub(super) parsed: usize,
}

impl FilesystemBackend {
    pub fn new(config: FileSystemConfig, db_path: impl Into<PathBuf>) -> Self {
        let db_path = db_path.into();
        if let Err(e) = recover_db_after_unclean_shutdown(&db_path) {
            warn!("FS startup recovery failed (non-fatal): {e}");
        }
        Self {
            root_path: PathBuf::from(&config.address),
            db_path,
            store_layout: config.store_layout,
            schema_init: Once::new(),
        }
    }

    /// Reachable from `backend_impl.rs`, `references.rs`, and `delete_impl.rs`.
    pub(super) fn with_db_connection<T>(
        &self,
        op: impl FnOnce(&rusqlite::Connection) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let conn = open_db(&self.db_path)?;
        self.schema_init.call_once(|| migrate_db_schema(&conn));
        let op_result = op(&conn);
        let close_result = close_db_connection(conn);

        let value = match op_result {
            Ok(v) => v,
            Err(e) => {
                if let Err(close_err) = close_result {
                    warn!("FS close after failed DB operation also failed: {close_err}");
                }
                return Err(e);
            }
        };

        close_result?;
        Ok(value)
    }

    /// Scan the root path, update the cache, and return all cached records.
    /// Reachable from `backend_impl.rs` (`query_studies*`).
    pub(super) fn scan_and_sync(
        &self,
        conn: &rusqlite::Connection,
        cancel: &QueryCancel,
        on_progress: &mut dyn FnMut(FsScanProgress),
    ) -> Result<Vec<InstanceRecord>, BackendError> {
        info!("FS scan_and_sync: root={:?}", self.root_path);
        let root_path_str = normalize_path_sep(self.root_path.to_string_lossy().into_owned());

        // Mark this root as freshly accessed, then evict roots that have not
        // been opened within the retention window. Stamping first guarantees
        // the active root is never a candidate for eviction.
        let now = now_unix();
        stamp_root(conn, &root_path_str, now);
        evict_stale_roots(conn, now, ROOT_MAX_AGE_SECS);

        // Collect all files on disk: normalized path → mtime
        let mut disk_files: HashMap<String, i64> = HashMap::new();
        for (i, entry) in WalkDir::new(&self.root_path)
            .follow_links(true)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .enumerate()
        {
            if i % 256 == 0 {
                cancel.check()?;
                // Enumeration is the slow phase on a network share and the total
                // is not known until it finishes, so report the running count
                // with `total = 0` — the UI reads that as "still enumerating"
                // and shows a live file count instead of a bare spinner.
                on_progress(FsScanProgress {
                    processed: i,
                    total: 0,
                    parsed: 0,
                });
            }
            let path = entry.path();
            let path_str = normalize_path_sep(path.to_string_lossy().into_owned());
            let mtime = file_mtime(path).unwrap_or(0);
            disk_files.insert(path_str, mtime);
        }
        let total = disk_files.len();

        // Load DB state: normalized path → mtime (DICOM files only)
        let db_files = load_file_mtimes_for_root(conn, &root_path_str)?;

        // Compute diff
        let to_process: Vec<String> = disk_files
            .iter()
            .filter(|&(path, &mtime)| db_files.get(path).copied() != Some(mtime))
            .map(|(path, _)| path.clone())
            .collect();
        let to_remove: Vec<String> = db_files
            .keys()
            .filter(|path| !disk_files.contains_key(*path))
            .cloned()
            .collect();

        debug!(
            "FS scan_and_sync: disk={total}, db={}, to_process={}, to_remove={}",
            db_files.len(),
            to_process.len(),
            to_remove.len()
        );

        // Fast path: nothing changed
        if to_process.is_empty() && to_remove.is_empty() {
            let cached_records = load_all_for_root(conn, &root_path_str)?;
            on_progress(FsScanProgress {
                processed: total,
                total,
                parsed: 0,
            });
            debug!(
                "FS scan_and_sync: fast path (no changes), {} cached records",
                cached_records.len()
            );
            return Ok(cached_records);
        }

        // Remove DB rows for files that no longer exist on disk
        for path in &to_remove {
            conn.execute(
                "DELETE FROM instance_references \
                 WHERE from_sop_instance_uid = \
                   (SELECT sop_instance_uid FROM instances WHERE file_path = ?1)",
                params![path],
            )
            .map_err(|e| BackendError(format!("DB reference cleanup failed: {e}")))?;
            conn.execute("DELETE FROM instances WHERE file_path = ?1", params![path])
                .map_err(|e| BackendError(format!("DB cleanup failed: {e}")))?;
        }

        // Parse new or modified files on a small worker pool (pure file I/O +
        // decode), while all DB writes stay on this thread — SQLite has a
        // single writer. Inserts are batched into chunked transactions so the
        // scan does not pay one commit per file; a chunk commits every
        // `SCAN_TXN_CHUNK` files so a cancelled scan keeps most of its work.
        // Non-DICOM files parse to None and are skipped.
        const SCAN_TXN_CHUNK: usize = 512;
        let txn = |sql: &str| {
            if let Err(e) = conn.execute_batch(sql) {
                warn!("[FS] scan: {sql} failed (non-fatal): {e}");
            }
        };

        let (work_tx, work_rx) = mpsc::channel::<String>();
        for path_str in &to_process {
            let _ = work_tx.send(path_str.clone());
        }
        drop(work_tx);
        let work_rx = Arc::new(Mutex::new(work_rx));

        let (res_tx, res_rx) = mpsc::channel::<(String, Option<ParsedInstance>)>();
        for _ in 0..fs_series_read_workers() {
            let work_rx = Arc::clone(&work_rx);
            let res_tx = res_tx.clone();
            std::thread::spawn(move || {
                loop {
                    let path_str = {
                        let guard = work_rx.lock().unwrap();
                        guard.recv()
                    };
                    let Ok(path_str) = path_str else { return };
                    let result = parse_dicom_file(std::path::Path::new(&path_str), &path_str);
                    // Consumer gone (scan cancelled) → stop working.
                    if res_tx.send((path_str, result)).is_err() {
                        return;
                    }
                }
            });
        }
        drop(res_tx);

        let mut parsed = 0usize;
        let mut processed = 0usize;
        let mut cancelled: Option<BackendError> = None;
        txn("BEGIN");
        while let Ok((path_str, result)) = res_rx.recv() {
            processed += 1;
            if processed.is_multiple_of(64)
                && let Err(e) = cancel.check()
            {
                cancelled = Some(e);
                break;
            }
            match result {
                Some(p) => {
                    for (seq_tag, seq_name, refs) in &p.references {
                        store_references(conn, &p.record.sop_instance_uid, refs, seq_tag, seq_name);
                    }
                    insert_instance(conn, &p.record, disk_files[&path_str]);
                    trace!(
                        "FS parsed: sop={} path={path_str}",
                        p.record.sop_instance_uid
                    );
                    parsed += 1;
                }
                None => trace!("FS skipped (not DICOM or missing UIDs): {path_str}"),
            }
            on_progress(FsScanProgress {
                processed,
                total,
                parsed,
            });
            if processed.is_multiple_of(SCAN_TXN_CHUNK) {
                txn("COMMIT");
                txn("BEGIN");
            }
        }
        // Unblock the workers before committing, then persist what was parsed
        // so far — also on cancellation, so the next scan resumes from here.
        drop(res_rx);
        txn("COMMIT");
        if let Some(e) = cancelled {
            return Err(e);
        }

        info!(
            "FS scan_and_sync done: parsed={parsed}, removed={}",
            to_remove.len()
        );
        load_all_for_root(conn, &root_path_str)
    }

    /// The active root as the normalized string used for DB path scoping.
    /// Reachable from `backend_impl.rs` and `delete_impl.rs`.
    pub(super) fn root_path_str(&self) -> String {
        normalize_path_sep(self.root_path.to_string_lossy().into_owned())
    }
}

/// Number of parallel reader threads used by `get_series_objects`. Bounded so a
/// large series does not oversubscribe the machine, while still overlapping disk
/// reads and DICOM parsing across cores.
/// Reachable from `backend_impl.rs` (`get_series_objects`), outside the `scan` module.
pub(super) fn fs_series_read_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8)
}

/// Open a full Part-10 object (including pixel data) for series retrieval,
/// mirroring the read semantics of the default `get_instance_object`. Returns
/// `None` (after logging) on a file that has vanished or fails to parse, so one
/// bad instance does not abort the whole series.
/// Reachable from `backend_impl.rs` (`get_series_objects`), outside the `scan` module.
pub(super) fn open_series_object(path: &std::path::Path) -> Option<DefaultDicomObject> {
    crate::dicomhelper::open::open_lenient(path)
        .map_err(|e| warn!("FS get_series_objects: read {} failed: {e}", path.display()))
        .ok()
}
