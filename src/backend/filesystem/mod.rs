mod db;
mod parser;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once, mpsc};

use rusqlite::{OptionalExtension, params};
use uuid::Uuid;
use walkdir::WalkDir;

use dicom_object::{DefaultDicomObject, OpenFileOptions, file::ReadPreamble};

use log::{debug, error, info, trace, warn};

use super::delete::{DeleteCapable, DeleteReport, DeleteScope, DeleteTarget};
use super::references::{InstanceReference, ReferenceQueryable};
use super::{
    BackendError, DicomAttribute, DicomBackend, Instance, LoadState, Patient, QueryCancel, Series,
    StudyQuery,
};
use crate::config::FileSystemConfig;
use db::{
    REFERENCES_FROM_SQL, ROOT_MAX_AGE_SECS, close_db_connection, delete_sops_in_root_txn,
    evict_stale_roots, file_path_for_sop_in_root, finalize_db_connection, insert_instance,
    load_all_for_root, load_file_mtimes_for_root, migrate_db_schema, open_db,
    paths_for_series_in_root, query_references, record_for_sop_in_root, records_for_scope,
    recover_db_after_unclean_shutdown, referrers_in_root, root_scope_params, stamp_root,
    store_references,
};
use parser::{
    InstanceRecord, ParsedInstance, file_mtime, group_into_patients,
    instance_attributes_from_record, now_unix, parse_dicom_file, record_matches_query,
};

// ---------------------------------------------------------------------------
// Backend struct
// ---------------------------------------------------------------------------

/// Normalize path separators to the OS-native separator.
/// On Windows this replaces `/` with `\` so that paths derived from a
/// forward-slash config address and paths produced by `WalkDir` are identical.
#[cfg(windows)]
fn normalize_path_sep(s: String) -> String {
    s.replace('/', "\\")
}

#[cfg(not(windows))]
fn normalize_path_sep(s: String) -> String {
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
    root_path: PathBuf,
    db_path: PathBuf,
    /// Guards the one-time schema maintenance pass (`migrate_db_schema`): it
    /// runs on the first backend call — always a worker thread — so per-call
    /// connection opens stay cheap and the UI thread never pays for ANALYZE.
    schema_init: Once,
}

#[derive(Debug, Clone, Copy)]
struct FsScanProgress {
    processed: usize,
    total: usize,
    parsed: usize,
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
            schema_init: Once::new(),
        }
    }

    fn with_db_connection<T>(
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
    fn scan_and_sync(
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
            // Check for a query timeout every so often during enumeration.
            if i % 256 == 0 {
                cancel.check()?;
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
}

/// Number of parallel reader threads used by `get_series_objects`. Bounded so a
/// large series does not oversubscribe the machine, while still overlapping disk
/// reads and DICOM parsing across cores.
fn fs_series_read_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8)
}

/// Open a full Part-10 object (including pixel data) for series retrieval,
/// mirroring the read semantics of the default `get_instance_object`. Returns
/// `None` (after logging) on a file that has vanished or fails to parse, so one
/// bad instance does not abort the whole series.
fn open_series_object(path: &std::path::Path) -> Option<DefaultDicomObject> {
    OpenFileOptions::new()
        .read_preamble(ReadPreamble::Auto)
        .open_file(path)
        .map_err(|e| warn!("FS get_series_objects: read {} failed: {e}", path.display()))
        .ok()
}

// ---------------------------------------------------------------------------
// DicomBackend implementation
// ---------------------------------------------------------------------------

impl DicomBackend for FilesystemBackend {
    fn name(&self) -> &str {
        "Filesystem"
    }

    fn shutdown(&self) -> Result<(), BackendError> {
        // Open/close once so SQLite can checkpoint and remove sidecar files.
        // This is the only place the WAL is checkpointed — per-call closes
        // deliberately skip it (see `close_db_connection`).
        let conn = open_db(&self.db_path)?;
        finalize_db_connection(conn)
    }

    fn query_studies(&self, query: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        debug!("FS query_studies: root={:?}", self.root_path);
        self.with_db_connection(|conn| {
            let records = self.scan_and_sync(conn, &QueryCancel::none(), &mut |_| {})?;
            debug!("FS query_studies: {} records after scan", records.len());

            let filtered: Vec<InstanceRecord> = records
                .into_iter()
                .filter(|r| record_matches_query(r, query))
                .collect();
            debug!("FS query_studies: {} records after filter", filtered.len());

            let mut patients = group_into_patients(filtered);
            info!("FS query_studies: {} patient(s) found", patients.len());

            // Strip instances — only study-level data is requested here.
            for patient in &mut patients {
                for study in &mut patient.studies {
                    study.series.clear();
                    study.load_state = LoadState::NotLoaded;
                }
            }

            Ok(patients)
        })
    }

    fn query_studies_with_progress(
        &self,
        query: &StudyQuery,
        on_progress: &mut dyn FnMut(usize, usize, usize),
    ) -> Result<Vec<Patient>, BackendError> {
        self.query_studies_cancellable(query, &QueryCancel::none(), on_progress)
    }

    fn query_studies_cancellable(
        &self,
        query: &StudyQuery,
        cancel: &QueryCancel,
        on_progress: &mut dyn FnMut(usize, usize, usize),
    ) -> Result<Vec<Patient>, BackendError> {
        debug!("FS query_studies_with_progress: root={:?}", self.root_path);
        self.with_db_connection(|conn| {
            let records = self.scan_and_sync(conn, cancel, &mut |p| {
                on_progress(p.processed, p.total, p.parsed);
            })?;
            debug!(
                "FS query_studies_with_progress: {} records after scan",
                records.len()
            );

            let filtered: Vec<InstanceRecord> = records
                .into_iter()
                .filter(|r| record_matches_query(r, query))
                .collect();
            debug!(
                "FS query_studies_with_progress: {} records after filter",
                filtered.len()
            );

            let mut patients = group_into_patients(filtered);
            info!(
                "FS query_studies_with_progress: {} patient(s) found",
                patients.len()
            );

            for patient in &mut patients {
                for study in &mut patient.studies {
                    study.series.clear();
                    study.load_state = LoadState::NotLoaded;
                }
            }

            Ok(patients)
        })
    }

    fn query_series(&self, study_instance_uid: &str) -> Result<Vec<Series>, BackendError> {
        self.with_db_connection(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT series_instance_uid, series_number, modality, series_description,
                        MIN(content_date), MIN(content_time)
                 FROM instances WHERE study_instance_uid = ?1
                 GROUP BY series_instance_uid",
                )
                .map_err(|e| BackendError(e.to_string()))?;

            let series: Vec<Series> = stmt
                .query_map(params![study_instance_uid], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4).unwrap_or_default(),
                        row.get::<_, String>(5).unwrap_or_default(),
                    ))
                })
                .map_err(|e| BackendError(e.to_string()))?
                .filter_map(|r| r.ok())
                .map(|(uid, num, modality, desc, s_date, s_time)| Series {
                    series_instance_uid: uid.clone(),
                    series_number: num.clone(),
                    modality: modality.clone(),
                    series_description: desc.clone(),
                    series_date: s_date,
                    series_time: s_time,
                    instances: Vec::new(),
                    attributes: vec![
                        DicomAttribute::new("(0020,000E)", "SeriesInstanceUID", &uid),
                        DicomAttribute::new("(0020,0011)", "SeriesNumber", &num),
                        DicomAttribute::new("(0008,0060)", "Modality", &modality),
                        DicomAttribute::new("(0008,103E)", "SeriesDescription", &desc),
                    ],
                    number_of_series_related_instances: None,
                    load_state: LoadState::NotLoaded,
                })
                .collect();

            Ok(series)
        })
    }

    fn query_instances(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        modality: &str,
    ) -> Result<Vec<Instance>, BackendError> {
        // Scope to the active root so stale rows for the same study/series under
        // a previous location (shared cache DB) don't produce duplicate instances.
        let root_path_str = normalize_path_sep(self.root_path.to_string_lossy().into_owned());
        let (root_exact, root_prefix) = root_scope_params(&root_path_str);
        self.with_db_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT sop_instance_uid, sop_class_uid, instance_number,
                        structure_set_label, structure_set_name, structure_set_date, structure_set_time,
                        rt_plan_label, rt_plan_name, rt_plan_description, rt_plan_date, rt_plan_time,
                        plan_intent, treatment_site,
                        content_date, content_time, dose_type, dose_comment, dose_summation_type,
                        image_position_patient, rows, columns
                 FROM instances
                 WHERE study_instance_uid = ?1 AND series_instance_uid = ?2
                   AND (file_path = ?3 OR file_path LIKE ?4)",
            ).map_err(|e| BackendError(e.to_string()))?;

            let instances: Vec<Instance> = stmt
                .query_map(params![study_instance_uid, series_instance_uid, root_exact, root_prefix], |row| {
                    Ok(InstanceRecord {
                        file_path: String::new(),
                        patient_id: String::new(),
                        patient_name: String::new(),
                        patient_birth_date: String::new(),
                        patient_sex: String::new(),
                        study_instance_uid: String::new(),
                        study_date: String::new(),
                        study_description: String::new(),
                        accession_number: String::new(),
                        series_instance_uid: String::new(),
                        series_number: String::new(),
                        modality: String::new(),
                        series_description: String::new(),
                        sop_instance_uid: row.get(0)?,
                        sop_class_uid: row.get(1)?,
                        instance_number: row.get(2)?,
                        structure_set_label: row.get(3)?,
                        structure_set_name: row.get(4)?,
                        structure_set_date: row.get(5)?,
                        structure_set_time: row.get(6)?,
                        rt_plan_label: row.get(7)?,
                        rt_plan_name: row.get(8)?,
                        rt_plan_description: row.get(9)?,
                        rt_plan_date: row.get(10)?,
                        rt_plan_time: row.get(11)?,
                        plan_intent: row.get(12)?,
                        treatment_site: row.get(13)?,
                        content_date: row.get(14)?,
                        content_time: row.get(15)?,
                        dose_type: row.get(16)?,
                        dose_comment: row.get(17)?,
                        dose_summation_type: row.get(18)?,
                        image_position_patient: row.get(19)?,
                        rows: row.get(20)?,
                        columns: row.get(21)?,
                    })
                })
                .map_err(|e| BackendError(e.to_string()))?
                .filter_map(|r| r.ok())
                .map(|rec| Instance {
                    sop_instance_uid: rec.sop_instance_uid.clone(),
                    sop_class_uid: rec.sop_class_uid.clone(),
                    instance_number: rec.instance_number.clone(),
                    attributes: instance_attributes_from_record(&rec, modality),
                })
                .collect();

            Ok(instances)
        })
    }

    fn get_instance(
        &self,
        _study_instance_uid: &str,
        _series_instance_uid: &str,
        sop_instance_uid: &str,
        _sop_class_uid: &str,
    ) -> Result<PathBuf, BackendError> {
        debug!("FS get_instance: sop={sop_instance_uid}");
        // Scope the lookup to the active root: the shared cache DB may hold a
        // stale row for this SOP under a previous location (e.g. after the
        // dataset was moved), and an unscoped query could return that dead path.
        let root_path_str = normalize_path_sep(self.root_path.to_string_lossy().into_owned());
        self.with_db_connection(|conn| {
            let path_str = file_path_for_sop_in_root(conn, sop_instance_uid, &root_path_str)?
                .ok_or_else(|| {
                    BackendError(format!("Instance not found in cache: {sop_instance_uid}"))
                })?;

            let path = PathBuf::from(&path_str);
            if !path.exists() {
                error!("FS get_instance: file no longer exists: {path_str}");
                return Err(BackendError(format!("File no longer exists: {path_str}")));
            }

            Ok(path)
        })
    }

    fn get_instance_object_until(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        sop_class_uid: &str,
        stop_tag: dicom_core::Tag,
    ) -> Result<DefaultDicomObject, BackendError> {
        // Resolve the on-disk path exactly as the full read does, then parse only up
        // to `stop_tag`. Reading from local disk we can genuinely stop early and never
        // touch the trailing payload (e.g. RT Dose pixel data), so this is where the
        // partial read pays off the most. Try Part-10 (Auto) first and fall back to a
        // preamble-less dataset, mirroring the filesystem indexer's `open_until`.
        let path = self.get_instance(
            study_instance_uid,
            series_instance_uid,
            sop_instance_uid,
            sop_class_uid,
        )?;
        OpenFileOptions::new()
            .read_until(stop_tag)
            .open_file(&path)
            .or_else(|_| {
                OpenFileOptions::new()
                    .read_preamble(ReadPreamble::Never)
                    .read_until(stop_tag)
                    .open_file(&path)
            })
            .map_err(|e| BackendError(e.to_string()))
    }

    fn get_series_objects(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        // Resolve every instance's on-disk path in a single DB round-trip, then
        // read and parse the files across a small worker pool. The default trait
        // implementation retrieves one instance at a time — a fresh DB connection
        // plus a full sequential parse per file — which is the dominant cost when
        // loading a large image series from disk. Parsed objects stream back to
        // `on_instance` as soon as each file is ready, so the caller's decode
        // pipeline overlaps with the reads still in flight.
        let root = self.root_path_str();
        let entries = self.with_db_connection(|conn| {
            paths_for_series_in_root(conn, study_instance_uid, series_instance_uid, &root)
        })?;
        debug!(
            "FS get_series_objects: series={series_instance_uid}, {} instance(s)",
            entries.len()
        );
        if entries.is_empty() {
            return Ok(());
        }

        // Work queue of file paths, drained by the reader threads.
        let (work_tx, work_rx) = mpsc::channel::<String>();
        for (_sop, path) in entries {
            let _ = work_tx.send(path);
        }
        drop(work_tx);
        let work_rx = Arc::new(Mutex::new(work_rx));

        // Parsed objects flow back here in completion order.
        let (obj_tx, obj_rx) = mpsc::channel::<DefaultDicomObject>();

        for _ in 0..fs_series_read_workers() {
            let work_rx = Arc::clone(&work_rx);
            let obj_tx = obj_tx.clone();
            std::thread::spawn(move || {
                loop {
                    let path = {
                        let guard = work_rx.lock().unwrap();
                        guard.recv()
                    };
                    let Ok(path) = path else { return };
                    if let Some(obj) = open_series_object(std::path::Path::new(&path)) {
                        // Consumer gone (caller stopped early) → stop working.
                        if obj_tx.send(obj).is_err() {
                            return;
                        }
                    }
                }
            });
        }
        drop(obj_tx);

        // Forward to the caller on this thread as objects arrive. The loop ends
        // once every worker has finished and dropped its sender.
        for obj in obj_rx {
            on_instance(obj);
        }
        Ok(())
    }

    fn local_series_paths(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
    ) -> Option<Vec<(String, PathBuf)>> {
        let root = self.root_path_str();
        match self.with_db_connection(|conn| {
            paths_for_series_in_root(conn, study_instance_uid, series_instance_uid, &root)
        }) {
            Ok(entries) => Some(
                entries
                    .into_iter()
                    .map(|(sop, path)| (sop, PathBuf::from(path)))
                    .collect(),
            ),
            Err(e) => {
                warn!(
                    "FS local_series_paths: {e}; falling back to per-instance retrieval \
                     for series {series_instance_uid}"
                );
                None
            }
        }
    }

    fn store_instance(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        info!("FS store_instance: {}", file_path.display());
        let dest_name = dicom_object::open_file(file_path)
            .ok()
            .and_then(|obj| {
                let uid = obj
                    .meta()
                    .media_storage_sop_instance_uid()
                    .trim()
                    .to_owned();
                if uid.is_empty() {
                    None
                } else {
                    Some(format!("{uid}.dcm"))
                }
            })
            .or_else(|| {
                file_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| format!("{}.dcm", Uuid::new_v4()));

        let dest = self.root_path.join(&dest_name);
        std::fs::copy(file_path, &dest).map_err(|e| {
            error!("FS store_instance: copy to {} failed: {e}", dest.display());
            BackendError(format!("FS store: copy to {}: {e}", dest.display()))
        })?;
        info!("FS store_instance: copied to {}", dest.display());
        Ok(())
    }

    fn store_instance_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        let uid = obj
            .meta()
            .media_storage_sop_instance_uid()
            .trim()
            .to_owned();
        let dest_name = if uid.is_empty() {
            format!("{}.dcm", Uuid::new_v4())
        } else {
            format!("{uid}.dcm")
        };
        let dest = self.root_path.join(&dest_name);
        info!("FS store_instance_object: sop={uid} → {}", dest.display());
        obj.write_to_file(&dest).map_err(|e| {
            error!(
                "FS store_instance_object: write to {} failed: {e}",
                dest.display()
            );
            BackendError(format!("FS store: write to {}: {e}", dest.display()))
        })?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// ReferenceQueryable implementation
// ---------------------------------------------------------------------------

impl ReferenceQueryable for FilesystemBackend {
    fn references_from(&self, sop_uid: &str) -> Result<Vec<InstanceReference>, BackendError> {
        self.with_db_connection(|conn| query_references(conn, REFERENCES_FROM_SQL, sop_uid, true))
    }

    fn references_to(&self, sop_uid: &str) -> Result<Vec<InstanceReference>, BackendError> {
        self.with_db_connection(|conn| {
            // JOIN instances on the *from* side so that to_study_instance_uid /
            // to_series_instance_uid carry the study/series of the referencing instance.
            // This lets NavigateToSop trigger lazy loading for that instance too.
            query_references(
                conn,
                "SELECT r.from_sop_instance_uid, r.to_sop_instance_uid, \
                        r.to_sop_class_uid, \
                        COALESCE(i.study_instance_uid, ''), \
                        COALESCE(i.series_instance_uid, ''), \
                        r.sequence_tag, r.sequence_name, \
                        (i.sop_instance_uid IS NOT NULL), \
                        COALESCE(i.modality, '') \
                 FROM instance_references r \
                 LEFT JOIN instances i ON i.sop_instance_uid = r.from_sop_instance_uid \
                 WHERE r.to_sop_instance_uid = ?1",
                sop_uid,
                false,
            )
        })
    }

    fn study_series_for_sop(
        &self,
        sop_uid: &str,
    ) -> Result<Option<(String, String)>, BackendError> {
        self.with_db_connection(|conn| {
            let result = conn
                .query_row(
                    "SELECT study_instance_uid, series_instance_uid \
                 FROM instances WHERE sop_instance_uid = ?1",
                    params![sop_uid],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()
                .map_err(|e| BackendError(e.to_string()))?;
            Ok(result)
        })
    }
}

// ---------------------------------------------------------------------------
// DeleteCapable implementation
// ---------------------------------------------------------------------------

fn delete_target_from_record(rec: InstanceRecord) -> DeleteTarget {
    DeleteTarget {
        patient_id: rec.patient_id,
        patient_name: rec.patient_name,
        study_instance_uid: rec.study_instance_uid,
        study_date: rec.study_date,
        study_description: rec.study_description,
        series_instance_uid: rec.series_instance_uid,
        modality: rec.modality,
        series_description: rec.series_description,
        sop_instance_uid: rec.sop_instance_uid,
        sop_class_uid: rec.sop_class_uid,
        instance_number: rec.instance_number,
        file_path: rec.file_path,
        shared: false,
    }
}

impl FilesystemBackend {
    /// The active root as the normalized string used for DB path scoping.
    fn root_path_str(&self) -> String {
        normalize_path_sep(self.root_path.to_string_lossy().into_owned())
    }
}

impl DeleteCapable for FilesystemBackend {
    fn collect_reference_closure(&self, sop_uid: &str) -> Result<Vec<DeleteTarget>, BackendError> {
        let root = self.root_path_str();
        self.with_db_connection(|conn| {
            // ── 1. Build the outgoing-reference closure under the active root ──
            let mut targets = Vec::new();
            let mut visited: HashSet<String> = HashSet::new();
            let mut queue: VecDeque<String> = VecDeque::new();
            visited.insert(sop_uid.to_owned());
            queue.push_back(sop_uid.to_owned());

            while let Some(sop) = queue.pop_front() {
                // Only instances present under the active root can be deleted.
                // A node absent here (e.g. referenced but not local, or living
                // under a different root) is skipped entirely — we neither
                // delete it nor traverse through it.
                let Some(rec) = record_for_sop_in_root(conn, &sop, &root)? else {
                    continue;
                };
                targets.push(delete_target_from_record(rec));

                for edge in query_references(conn, REFERENCES_FROM_SQL, &sop, true)? {
                    if edge.available && visited.insert(edge.to_sop_instance_uid.clone()) {
                        queue.push_back(edge.to_sop_instance_uid);
                    }
                }
            }

            // ── 2. Flag dependencies that are still needed elsewhere ──────────
            // A dependency is "shared" if any instance outside the deletion set
            // references it (i.e. it belongs to another tree too); deleting it
            // would leave that other tree dangling. The selected instance itself
            // is never flagged — it is the explicit target, and its own consumers
            // (e.g. an RT Dose pointing at a deleted RT Plan) do not veto that
            // choice. Flagging cascades: once a node is treated as kept, whatever
            // it in turn depends on is still needed, so we iterate to a fixpoint.
            // Shared targets are still returned (and shown), just de-selected by
            // default so the user can consciously override the warning.
            let root_sop = sop_uid.to_owned();
            let mut deletable: HashSet<String> =
                targets.iter().map(|t| t.sop_instance_uid.clone()).collect();

            // Precompute each candidate's local referrers once (no DB work in the
            // fixpoint loop).
            let mut referrers: HashMap<String, Vec<String>> = HashMap::new();
            for sop in &deletable {
                referrers.insert(sop.clone(), referrers_in_root(conn, sop, &root)?);
            }

            loop {
                let keep: Vec<String> = deletable
                    .iter()
                    .filter(|sop| **sop != root_sop)
                    .filter(|sop| {
                        referrers
                            .get(*sop)
                            .is_some_and(|refs| refs.iter().any(|r| !deletable.contains(r)))
                    })
                    .cloned()
                    .collect();
                if keep.is_empty() {
                    break;
                }
                for sop in keep {
                    deletable.remove(&sop);
                }
            }

            for t in &mut targets {
                t.shared = !deletable.contains(&t.sop_instance_uid);
            }
            Ok(targets)
        })
    }

    fn collect_scope(&self, scope: &DeleteScope) -> Result<Vec<DeleteTarget>, BackendError> {
        // The local index is keyed by each level's own UID; parent UIDs in the
        // scope are only needed by remote backends.
        let (column, value): (&str, &str) = match scope {
            DeleteScope::Patient(id) => ("patient_id", id),
            DeleteScope::Study { study_uid } => ("study_instance_uid", study_uid),
            DeleteScope::Series { series_uid, .. } => ("series_instance_uid", series_uid),
            DeleteScope::Instance { sop_uid, .. } => ("sop_instance_uid", sop_uid),
        };
        let root = self.root_path_str();
        self.with_db_connection(|conn| {
            Ok(records_for_scope(conn, column, value, &root)?
                .into_iter()
                .map(delete_target_from_record)
                .collect())
        })
    }

    fn delete_instances(
        &self,
        checked: &[DeleteTarget],
        _all: &[DeleteTarget],
        _max_cover: crate::backend::delete::CoverLevel,
        on_progress: &mut dyn FnMut(usize, usize),
    ) -> Result<DeleteReport, BackendError> {
        let root = self.root_path_str();
        let total = checked.len();
        self.with_db_connection(|conn| {
            let mut report = DeleteReport::default();
            let mut to_purge: Vec<String> = Vec::new();

            for (idx, target) in checked.iter().enumerate() {
                let sop = &target.sop_instance_uid;
                match file_path_for_sop_in_root(conn, sop, &root)? {
                    Some(path) => match trash::delete(&path) {
                        Ok(()) => {
                            report.deleted.push(sop.clone());
                            to_purge.push(sop.clone());
                        }
                        Err(e) => {
                            // A file that already vanished is fine — let the row go.
                            if std::path::Path::new(&path).exists() {
                                warn!("[FS] delete: trashing {path} failed: {e}");
                                report.failed.push((sop.clone(), e.to_string()));
                            } else {
                                report.deleted.push(sop.clone());
                                to_purge.push(sop.clone());
                            }
                        }
                    },
                    // No file under this root: nothing on disk, but purge any
                    // stray index/reference rows keyed by this SOP.
                    None => {
                        report.deleted.push(sop.clone());
                        to_purge.push(sop.clone());
                    }
                }
                on_progress(idx + 1, total);
            }

            delete_sops_in_root_txn(conn, &to_purge, &root)?;
            Ok(report)
        })
    }

    fn removal_mode(&self) -> crate::backend::delete::RemovalMode {
        crate::backend::delete::RemovalMode::RecycleBin
    }
}

#[cfg(test)]
mod delete_tests {
    use super::FilesystemBackend;
    use super::db::{finalize_db_connection, open_db};
    use crate::backend::delete::{DeleteCapable, DeleteTarget};
    use crate::config::FileSystemConfig;
    use rusqlite::params;
    use std::path::{Path, PathBuf};
    use uuid::Uuid;

    fn temp_env() -> (PathBuf, PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("dcmb-del-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("cache.db");
        let root = dir.to_string_lossy().into_owned();
        (dir, db, root)
    }

    /// Seed instances (under `root`) and their outgoing reference edges.
    fn seed(db: &Path, root: &str, sops: &[&str], refs: &[(&str, &str)]) {
        let sep = std::path::MAIN_SEPARATOR;
        let conn = open_db(db).unwrap();
        for sop in sops {
            conn.execute(
                "INSERT INTO instances (file_path, file_mtime, patient_id, patient_name, \
                 patient_birth_date, patient_sex, study_instance_uid, study_date, \
                 study_description, accession_number, series_instance_uid, series_number, \
                 modality, series_description, sop_instance_uid, sop_class_uid, instance_number) \
                 VALUES (?1,0,'p','n','','','st','','','','se','','CT','',?2,'','')",
                params![format!("{root}{sep}{sop}.dcm"), sop],
            )
            .unwrap();
        }
        for (from, to) in refs {
            conn.execute(
                "INSERT INTO instance_references (from_sop_instance_uid, to_sop_instance_uid, \
                 to_sop_class_uid, sequence_tag, sequence_name) VALUES (?1,?2,'','t','seq')",
                params![from, to],
            )
            .unwrap();
        }
        finalize_db_connection(conn).unwrap();
    }

    /// Sorted `(sop, shared)` pairs from a closure result.
    fn sorted_flags(targets: Vec<DeleteTarget>) -> Vec<(String, bool)> {
        let mut v: Vec<(String, bool)> = targets
            .into_iter()
            .map(|t| (t.sop_instance_uid, t.shared))
            .collect();
        v.sort();
        v
    }

    fn backend(root: &str, db: &Path) -> FilesystemBackend {
        FilesystemBackend::new(
            FileSystemConfig {
                name: None,
                address: root.to_owned(),
                query_on_connect: true,
            },
            db.to_owned(),
        )
    }

    #[test]
    fn closure_deletes_exclusive_tree() {
        // plan → structset → ct, nothing shared: the whole tree is deletable and
        // nothing is flagged as shared.
        let (dir, db, root) = temp_env();
        seed(
            &db,
            &root,
            &["plan", "structset", "ct"],
            &[("plan", "structset"), ("structset", "ct")],
        );
        let flags = sorted_flags(
            backend(&root, &db)
                .collect_reference_closure("plan")
                .unwrap(),
        );
        assert_eq!(
            flags,
            vec![
                ("ct".to_owned(), false),
                ("plan".to_owned(), false),
                ("structset".to_owned(), false),
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn closure_flags_shared_dependency() {
        // Two plans share a structure set (and its CT). Deleting planA's tree
        // still lists the shared structset + ct, but flags them as shared (so the
        // UI de-selects them) because planB still needs them. planA is not shared.
        let (dir, db, root) = temp_env();
        seed(
            &db,
            &root,
            &["planA", "planB", "structset", "ct"],
            &[
                ("planA", "structset"),
                ("planB", "structset"),
                ("structset", "ct"),
            ],
        );
        let flags = sorted_flags(
            backend(&root, &db)
                .collect_reference_closure("planA")
                .unwrap(),
        );
        assert_eq!(
            flags,
            vec![
                ("ct".to_owned(), true),
                ("planA".to_owned(), false),
                ("structset".to_owned(), true),
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn closure_terminates_on_reference_cycle() {
        // a ↔ b cycle: the walk must terminate and return both nodes, unshared.
        let (dir, db, root) = temp_env();
        seed(&db, &root, &["a", "b"], &[("a", "b"), ("b", "a")]);
        let flags = sorted_flags(backend(&root, &db).collect_reference_closure("a").unwrap());
        assert_eq!(
            flags,
            vec![("a".to_owned(), false), ("b".to_owned(), false)]
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
