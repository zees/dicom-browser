use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once, mpsc};

use rusqlite::{OptionalExtension, params};
use walkdir::WalkDir;

use dicom_object::DefaultDicomObject;

use log::{debug, info, trace, warn};

use super::db::{
    close_db_connection, delete_outgoing_references, insert_instance, load_all_for_root,
    load_file_mtimes_for_root, migrate_db_schema, open_db, recover_db_after_unclean_shutdown,
    stamp_root, store_references, sweep_orphan_uids,
};
use super::db::{file_paths_for_patient_in_root, records_for_scope};
use super::parser::{
    InstanceRecord, ParsedInstance, entry_mtime, file_mtime, group_into_patients, now_unix,
    parse_dicom_file,
};
use crate::backend::watch::{IndexDelta, TouchedSeries, WatchableRoot, is_within_root};
use crate::backend::{BackendError, LoadState, Patient, QueryCancel};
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

/// What a scan reports while it runs.
pub(super) trait ScanSink {
    fn progress(&mut self, _p: FsScanProgress) {}

    /// Whether [`records`](Self::records) is wanted at all. The warm snapshot
    /// costs a full read of the root's index rows, which only a caller that
    /// shows partial results should pay for.
    fn wants_records(&self) -> bool {
        false
    }

    /// Index rows known so far (plan-45 §3.5): first the root's rows from the
    /// previous scan (the warm snapshot, possibly stale), then each chunk of
    /// newly indexed rows once it is committed — so a study shown in the tree
    /// is already visible to the `query_series` its expansion triggers.
    fn records(&mut self, _records: Vec<InstanceRecord>) {}
}

/// A sink that wants nothing.
impl ScanSink for () {}

/// While a scan feeds partial results, commit (and report) at least this often
/// even when a chunk has not filled — a slow share can take many seconds per
/// `SCAN_TXN_CHUNK` files.
const PARTIAL_FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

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
    #[tracing::instrument(name = "fs.scan", skip_all)]
    pub(super) fn scan_and_sync(
        &self,
        conn: &rusqlite::Connection,
        cancel: &QueryCancel,
        sink: &mut dyn ScanSink,
    ) -> Result<Vec<InstanceRecord>, BackendError> {
        info!("FS scan_and_sync: root={:?}", self.root_path);
        let root_path_str = normalize_path_sep(self.root_path.to_string_lossy().into_owned());

        // Mark this root as freshly opened: the retention sweep over the index
        // files (`index_files::sweep`) goes by this stamp.
        stamp_root(conn, &root_path_str, now_unix());

        // Reopening a folder: the index already describes it as of the last
        // scan. Show that at once rather than after enumeration, which on a
        // network share takes minutes; the final result reconciles whatever
        // changed since (plan-45 §3.5).
        if sink.wants_records() {
            let snapshot = load_all_for_root(conn, &root_path_str)?;
            if !snapshot.is_empty() {
                debug!(
                    "FS scan_and_sync: warm snapshot of {} records",
                    snapshot.len()
                );
                sink.records(snapshot);
            }
        }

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
                sink.progress(FsScanProgress {
                    processed: i,
                    total: 0,
                    parsed: 0,
                });
            }
            let path_str = normalize_path_sep(entry.path().to_string_lossy().into_owned());
            let mtime = entry_mtime(&entry).unwrap_or(0);
            disk_files.insert(path_str, mtime);
        }
        let total = disk_files.len();

        // Load DB state: normalized path → mtime (DICOM files only)
        let db_files = load_file_mtimes_for_root(conn, &root_path_str)?;

        if !apply_sync(conn, &disk_files, &db_files, total, cancel, sink, None)? {
            sink.progress(FsScanProgress {
                processed: total,
                total,
                parsed: 0,
            });
            debug!("FS scan_and_sync: fast path (no changes)");
        }
        load_all_for_root(conn, &root_path_str)
    }

    /// Reconcile the index for exactly `paths` instead of the whole root.
    ///
    /// This is the watcher's entry point (plan-35 3.1): a full `scan_and_sync`
    /// enumerates and stats every file under the root, which is the expensive
    /// phase on a network share, so reacting to a handful of changed files must
    /// not pay it. The diff/parse/insert machinery is the same `apply_sync` the
    /// full scan uses; only the way `disk_files` is gathered differs.
    ///
    /// `force` re-parses every given *file* even when its mtime matches the
    /// index. A file this app has just rewritten needs that: mtimes are whole
    /// seconds, so a second save within the same second looks unchanged
    /// (plan-55 G3). The watcher never forces.
    pub(super) fn sync_paths_in(
        &self,
        conn: &rusqlite::Connection,
        paths: &[PathBuf],
        force: bool,
    ) -> Result<IndexDelta, BackendError> {
        // If the root itself is gone -- an unmounted share, a disconnected
        // drive, a renamed folder -- every path under it reads as "removed" and
        // a naive reconciliation would wipe the whole index for this root. That
        // index is expensive to rebuild and still an accurate description of
        // what was there, so leave it alone and let the next successful query
        // reconcile it (plan-35 9.4).
        if !self.root_path.exists() {
            warn!(
                "FS sync_paths: root {} is not reachable; leaving the index untouched",
                self.root_path.display()
            );
            return Ok(IndexDelta::default());
        }

        let mut disk_files: HashMap<String, i64> = HashMap::new();
        // Path prefixes whose DB rows take part in this reconciliation. A row
        // under a scope that is no longer on disk is a removal.
        let mut scopes: Vec<String> = Vec::new();

        for path in paths {
            if !is_within_root(path, &self.root_path) {
                // Events can name paths outside the root we asked about (a
                // shared parent, a symlink, a stale event after a reconnect).
                // Writing rows for those would attribute another archive's
                // files to this one.
                continue;
            }
            let norm = normalize_path_sep(path.to_string_lossy().into_owned());
            if path.is_dir() {
                // A directory event means "reconcile this subtree". Walking it
                // rather than trusting per-file events also closes the inotify
                // race where files created inside a brand-new directory land
                // before the watch on that directory does.
                for entry in WalkDir::new(path)
                    .follow_links(true)
                    .into_iter()
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_type().is_file())
                {
                    let p = normalize_path_sep(entry.path().to_string_lossy().into_owned());
                    // A real stat, not `entry_mtime`: the watcher reacts to
                    // files being written right now, and NTFS updates the
                    // directory listing's timestamps lazily.
                    let mtime = file_mtime(entry.path()).unwrap_or(0);
                    disk_files.insert(p, mtime);
                }
            } else if path.is_file() {
                disk_files.insert(norm.clone(), file_mtime(path).unwrap_or(0));
            }
            // A path that is neither any more (it is gone) contributes no disk
            // entry, so every row in its scope becomes a removal -- which is
            // right whether it was a single file or a whole folder.
            scopes.push(norm);
        }

        if scopes.is_empty() {
            return Ok(IndexDelta::default());
        }

        // `load_file_mtimes_for_root` scopes by "this path, or anything under
        // it" (`root_scope_params`), which holds for any prefix: a subtree is
        // just a narrower root.
        let mut db_files: HashMap<String, i64> = HashMap::new();
        for scope in &scopes {
            db_files.extend(load_file_mtimes_for_root(conn, scope)?);
        }
        if force {
            // No real mtime equals this, so `apply_sync` re-parses the file.
            for path in disk_files.keys() {
                if let Some(mtime) = db_files.get_mut(path) {
                    *mtime = i64::MIN;
                }
            }
        }

        let total = disk_files.len();
        let mut touched: Vec<TouchedSeries> = Vec::new();
        apply_sync(
            conn,
            &disk_files,
            &db_files,
            total,
            &QueryCancel::none(),
            &mut (),
            Some(&mut touched),
        )?;
        let delta = IndexDelta::from_touches(touched);
        if !delta.is_empty() {
            info!(
                "FS sync_paths: {} series touched by {} path(s)",
                delta.touched.len(),
                paths.len()
            );
        }
        Ok(delta)
    }

    /// The active root as the normalized string used for DB path scoping.
    /// Reachable from `backend_impl.rs` and `delete_impl.rs`.
    pub(super) fn root_path_str(&self) -> String {
        normalize_path_sep(self.root_path.to_string_lossy().into_owned())
    }
}

/// Coordinates of the instance stored at `path`, read before its row is deleted.
fn touched_series_for_path(conn: &rusqlite::Connection, path: &str) -> Option<TouchedSeries> {
    conn.query_row(
        "SELECT patient_id, study_instance_uid, series_instance_uid \
         FROM instances WHERE file_path = ?1",
        params![path],
        |row| {
            Ok(TouchedSeries {
                patient_id: row.get(0)?,
                study_instance_uid: row.get(1)?,
                series_instance_uid: row.get(2)?,
            })
        },
    )
    .ok()
}

/// Drop every reference the instance stored at `path` makes. Keyed by that
/// row's SOP UID, which is read before the row itself goes or is replaced.
fn clear_references_of_path(conn: &rusqlite::Connection, path: &str) -> Result<(), BackendError> {
    let sop: Option<String> = conn
        .prepare_cached("SELECT sop_instance_uid FROM instances WHERE file_path = ?1")
        .and_then(|mut stmt| stmt.query_row(params![path], |r| r.get(0)))
        .optional()
        .map_err(|e| BackendError(format!("DB reference cleanup failed: {e}")))?;
    let Some(sop) = sop else { return Ok(()) };
    delete_outgoing_references(conn, &sop)
        .map(|_| ())
        .map_err(|e| BackendError(format!("DB reference cleanup failed: {e}")))
}

/// Reconcile `db_files` (what the index holds) against `disk_files` (what is on
/// disk) over whatever scope the caller gathered them for: the whole root in
/// `scan_and_sync`, a handful of paths in `sync_paths_in`.
///
/// Returns `false` when nothing differed, so the caller can take its fast path.
fn apply_sync(
    conn: &rusqlite::Connection,
    disk_files: &HashMap<String, i64>,
    db_files: &HashMap<String, i64>,
    total: usize,
    cancel: &QueryCancel,
    sink: &mut dyn ScanSink,
    // `Some` only on the incremental path: collecting coordinates costs one
    // extra SELECT per removed file, which a full scan has no use for.
    mut touched: Option<&mut Vec<TouchedSeries>>,
) -> Result<bool, BackendError> {
    let mut to_process: Vec<String> = disk_files
        .iter()
        .filter(|&(path, &mtime)| db_files.get(path).copied() != Some(mtime))
        .map(|(path, _)| path.clone())
        .collect();
    // Path order, not `HashMap` order: files of one series sit in one
    // directory, so the readers stay close together on disk and the OS
    // read-ahead helps (plan-84 §1).
    to_process.sort_unstable();
    let to_remove: Vec<String> = db_files
        .keys()
        .filter(|path| !disk_files.contains_key(*path))
        .cloned()
        .collect();

    debug!(
        "FS apply_sync: disk={total}, db={}, to_process={}, to_remove={}",
        db_files.len(),
        to_process.len(),
        to_remove.len()
    );

    if to_process.is_empty() && to_remove.is_empty() {
        return Ok(false);
    }

    // Whether any instance's references were dropped (a removal or a rewrite),
    // so reference UIDs may have been orphaned.
    let mut retired_refs = !to_remove.is_empty();

    // Remove DB rows for files that no longer exist on disk
    for path in &to_remove {
        // Read the coordinates before deleting: afterwards there is nothing
        // left to say which series lost an instance.
        if let Some(acc) = touched.as_deref_mut()
            && let Some(t) = touched_series_for_path(conn, path)
        {
            acc.push(t);
        }
        clear_references_of_path(conn, path)?;
        conn.execute("DELETE FROM instances WHERE file_path = ?1", params![path])
            .map_err(|e| BackendError(format!("DB cleanup failed: {e}")))?;
    }

    // Parse new or modified files on a small worker pool (pure file I/O +
    // decode), while all DB writes stay on this thread -- SQLite has a single
    // writer. Inserts are batched into chunked transactions so the scan does
    // not pay one commit per file; a chunk commits every `SCAN_TXN_CHUNK`
    // files so a cancelled scan keeps most of its work. Non-DICOM files parse
    // to None and are skipped.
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
                // Consumer gone (scan cancelled) -> stop working.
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
    // Rows inserted since the last commit, handed to the sink once committed.
    let wants_records = sink.wants_records();
    let mut uncommitted: Vec<InstanceRecord> = Vec::new();
    let mut last_commit = std::time::Instant::now();
    txn("BEGIN");
    while let Ok((path_str, result)) = res_rx.recv() {
        processed += 1;
        if processed.is_multiple_of(64)
            && let Err(e) = cancel.check()
        {
            cancelled = Some(e);
            break;
        }
        // A file the index already has was *rewritten*, not added. Its row may
        // now describe another patient/study/series, and its references may
        // have changed or gone, so the old row is retired first (plan-55 G1,
        // G2): its coordinates count as touched — the series it left must be
        // refreshed too — and every reference it made is dropped, rather than
        // only those under sequences the new content still has.
        let rewritten = db_files.contains_key(&path_str);
        if rewritten {
            retired_refs = true;
            if let Some(acc) = touched.as_deref_mut()
                && let Some(t) = touched_series_for_path(conn, &path_str)
            {
                acc.push(t);
            }
            if let Err(e) = clear_references_of_path(conn, &path_str) {
                warn!("[FS] scan: {e} (non-fatal)");
            }
        }
        match result {
            Some(p) => {
                for (seq_tag, seq_name, refs) in &p.references {
                    store_references(conn, &p.record.sop_instance_uid, refs, seq_tag, seq_name);
                }
                if let Some(acc) = touched.as_deref_mut() {
                    acc.push(TouchedSeries {
                        patient_id: p.record.patient_id.clone(),
                        study_instance_uid: p.record.study_instance_uid.clone(),
                        series_instance_uid: p.record.series_instance_uid.clone(),
                    });
                }
                insert_instance(conn, &p.record, disk_files[&path_str]);
                trace!(
                    "FS parsed: sop={} path={path_str}",
                    p.record.sop_instance_uid
                );
                parsed += 1;
                if wants_records {
                    uncommitted.push(p.record);
                }
            }
            None => {
                // A rewrite that no longer parses keeps no stale row behind.
                if rewritten
                    && let Err(e) = conn.execute(
                        "DELETE FROM instances WHERE file_path = ?1",
                        params![path_str],
                    )
                {
                    warn!("[FS] scan: dropping unparsable {path_str} failed: {e}");
                }
                trace!("FS skipped (not DICOM or missing UIDs): {path_str}")
            }
        }
        sink.progress(FsScanProgress {
            processed,
            total,
            parsed,
        });
        let flush_due = wants_records
            && !uncommitted.is_empty()
            && last_commit.elapsed() >= PARTIAL_FLUSH_INTERVAL;
        if processed.is_multiple_of(SCAN_TXN_CHUNK) || flush_due {
            txn("COMMIT");
            txn("BEGIN");
            last_commit = std::time::Instant::now();
            if !uncommitted.is_empty() {
                sink.records(std::mem::take(&mut uncommitted));
            }
        }
    }
    // Unblock the workers before committing, then persist what was parsed so
    // far -- also on cancellation, so the next scan resumes from here.
    drop(res_rx);
    txn("COMMIT");
    if retired_refs {
        sweep_orphan_uids(conn);
    }
    if let Some(e) = cancelled {
        return Err(e);
    }
    // No final `records` call: the caller's result is built from the index
    // right after this and supersedes every partial.

    info!(
        "FS apply_sync done: parsed={parsed}, removed={}",
        to_remove.len()
    );
    Ok(true)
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

// ---------------------------------------------------------------------------
// Watch capability (plan-35)
// ---------------------------------------------------------------------------

/// The shallowest directories under `root` that hold `files` — one per
/// first-level subdirectory — or `None` when a file sits in the root itself
/// (plan-47 §4.6).
///
/// Shallowest rather than the exact common ancestor of each group, because the
/// point is to catch what is *not* indexed yet: under the default
/// `PatientStudySeries` layout the first level is the patient directory, so a
/// study subfolder added since the last scan is inside the reconciled subtree.
/// Stopping at the common ancestor of the known files would exclude exactly
/// that folder whenever the patient currently has a single series.
///
/// `None` means "no narrowing was possible" — never "nothing changed".
fn collapse_to_ancestors(files: &[String], root: &std::path::Path) -> Option<Vec<PathBuf>> {
    let mut kept: Vec<PathBuf> = Vec::new();
    for file in files {
        let dir = std::path::Path::new(file).parent()?;
        let Ok(relative) = dir.strip_prefix(root) else {
            continue; // indexed under a different root; not ours to reconcile
        };
        let Some(first) = relative.components().next() else {
            // The file lives directly in the root, so the only subtree that
            // contains it is the root: narrowing achieved nothing.
            return None;
        };
        let top = root.join(first);
        if !kept.contains(&top) {
            kept.push(top);
        }
    }
    // A patient with no indexed file: there is nothing to narrow *to*, and an
    // empty path list would read as "reconcile nothing".
    (!kept.is_empty()).then_some(kept)
}

impl WatchableRoot for FilesystemBackend {
    fn watch_root(&self) -> PathBuf {
        self.root_path.clone()
    }

    fn sync_paths(&self, paths: &[PathBuf]) -> Result<IndexDelta, BackendError> {
        if paths.is_empty() {
            return Ok(IndexDelta::default());
        }
        self.with_db_connection(|conn| self.sync_paths_in(conn, paths, false))
    }

    /// The shallowest directories under the root that hold this patient's
    /// indexed files (plan-47 §4.6).
    ///
    /// Under [`StoreLayout::PatientStudySeries`] this is exactly the patient
    /// directory, so `sync_paths` on it reconciles the whole subtree and a
    /// *new study subfolder* is found too. Under a flat or foreign layout the
    /// set degenerates to the root, and the answer is an honest `None` rather
    /// than a root-wide walk dressed up as a scoped one.
    fn patient_paths(&self, patient_id: &str) -> Result<Option<Vec<PathBuf>>, BackendError> {
        if patient_id.trim().is_empty() {
            return Ok(None);
        }
        let root = self.root_path_str();
        let files = self
            .with_db_connection(|conn| file_paths_for_patient_in_root(conn, patient_id, &root))?;
        Ok(collapse_to_ancestors(
            &files,
            std::path::Path::new(&self.root_path),
        ))
    }

    /// `group_into_patients` over `records_for_scope` — the same grouping a
    /// full query performs, narrowed to these studies and with no `WalkDir`.
    fn refresh_studies(&self, study_uids: &[String]) -> Result<Vec<Patient>, BackendError> {
        if study_uids.is_empty() {
            return Ok(Vec::new());
        }
        let root = self.root_path_str();
        self.with_db_connection(|conn| {
            let mut records: Vec<InstanceRecord> = Vec::new();
            for uid in study_uids {
                records.extend(records_for_scope(conn, "study_instance_uid", uid, &root)?);
            }
            let mut patients = group_into_patients(records);
            // Series load lazily, exactly as they do after `query_studies`.
            for patient in &mut patients {
                for study in &mut patient.studies {
                    study.series.clear();
                    study.load_state = LoadState::NotLoaded;
                }
            }
            Ok(patients)
        })
    }
}
