//! Background worker for the tabs that operate on a whole tree scope
//! ("Create Zip file…", and the anonymizer of plan-33).
//!
//! Runs two jobs that overlap in time:
//!   * **Query** – walk the DICOM hierarchy below the selected scope (series and
//!     instances), streaming each discovered level back to the tab so the
//!     checkbox tree fills in incrementally.
//!   * **Retrieve** – as instances are discovered they are fed to a second
//!     pool that pulls each Part-10 file (via the backend) into the tab's
//!     temporary folder. The pool is sized by the backend's
//!     `retrieve_parallelism()`, so a DIMSE peer sees at most its configured
//!     `max_associations`; retrieval runs in parallel with querying.
//!
//! Work is queued as jobs. Normally a job is one instance; when the backend
//! [prefers series batches](DicomBackend::prefers_series_batches) (DIMSE
//! C-MOVE), a job is everything wanted from one series, so the backend can
//! move it with a single SERIES-level request.
//!
//! In [`FetchMode::QueryOnly`] (the selection tab of plan-67) there is no
//! retrieval half: the hierarchy is queried and `RetrieveDone` follows
//! `QueryDone` at once.
//!
//! The message and seed types are egui-free and live in
//! [`crate::backend::scope_fetch`]; this module is the egui-aware driver.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use crate::app::TempDirGuard;
use crate::backend::scope_fetch::{InstanceSeed, ScopeFetchMsg, ScopeSpec, SeriesSeed};
use crate::backend::{DicomBackend, RetrieveRef, is_scratch_retrieval};

/// Instances retrieved together — one instance, or one series' worth.
type RetrieveJob = Vec<RetrieveRef>;

/// Whether a scope fetch also pulls the instances it finds.
pub enum FetchMode {
    /// Retrieve every discovered instance into the guarded temp folder.
    QueryAndRetrieve(Arc<TempDirGuard>),
    /// Only walk the hierarchy; nothing is downloaded (plan-67 §4.1).
    QueryOnly,
}

/// Queue `refs` (all from one series) as one job, or one job per instance.
/// `None`: nothing is retrieved.
fn queue_series(ret_tx: Option<&Sender<RetrieveJob>>, per_series: bool, refs: Vec<RetrieveRef>) {
    let Some(ret_tx) = ret_tx else {
        return;
    };
    if refs.is_empty() {
        return;
    }
    if per_series {
        let _ = ret_tx.send(refs);
    } else {
        for r in refs {
            let _ = ret_tx.send(vec![r]);
        }
    }
}

pub fn run_scope_fetch(
    backend: Arc<dyn DicomBackend>,
    scope: ScopeSpec,
    mode: FetchMode,
    cancel: Arc<AtomicBool>,
    ui_tx: Sender<ScopeFetchMsg>,
    ctx: egui::Context,
) {
    let per_series = backend.prefers_series_batches();
    let retrieval = match mode {
        FetchMode::QueryAndRetrieve(temp_guard) => {
            Some(spawn_retrieval(&backend, temp_guard, &cancel, &ui_tx, &ctx))
        }
        FetchMode::QueryOnly => None,
    };
    let ret_tx = retrieval.as_ref().map(|(tx, _)| tx);

    // ── Query (on this thread) ────────────────────────────────────────────
    match scope {
        ScopeSpec::Instances(items) => {
            // Group by series (first-seen order) so a series-batching backend
            // can decide per series; otherwise each instance is its own job.
            let mut series: Vec<Vec<RetrieveRef>> = Vec::new();
            let mut index_of: std::collections::HashMap<(String, String), usize> =
                std::collections::HashMap::new();
            for (study_uid, series_uid, sop_uid, sop_class_uid) in items {
                let i = *index_of
                    .entry((study_uid.clone(), series_uid.clone()))
                    .or_insert_with(|| {
                        series.push(Vec::new());
                        series.len() - 1
                    });
                series[i].push(RetrieveRef::new(
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                ));
            }
            for refs in series {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                queue_series(ret_tx, per_series, refs);
            }
        }
        ScopeSpec::Series(targets) => {
            for (study_uid, series_uid, modality) in targets {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                query_instances(
                    &backend,
                    &study_uid,
                    &series_uid,
                    &modality,
                    &ui_tx,
                    ret_tx,
                    per_series,
                    &ctx,
                );
            }
        }
        ScopeSpec::Studies(study_uids) => {
            for study_uid in study_uids {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                match backend.query_series(&study_uid) {
                    Ok(series_list) => {
                        let seeds = series_list
                            .iter()
                            .map(|s| SeriesSeed {
                                series_uid: s.series_instance_uid.clone(),
                                modality: s.modality.clone(),
                                description: s.series_description.clone(),
                            })
                            .collect();
                        let _ = ui_tx.send(ScopeFetchMsg::SeriesFound {
                            study_uid: study_uid.clone(),
                            series: seeds,
                        });
                        ctx.request_repaint();
                        for s in &series_list {
                            if cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            query_instances(
                                &backend,
                                &study_uid,
                                &s.series_instance_uid,
                                &s.modality,
                                &ui_tx,
                                ret_tx,
                                per_series,
                                &ctx,
                            );
                        }
                    }
                    Err(e) => {
                        let _ = ui_tx.send(ScopeFetchMsg::QueryError(format!(
                            "Series for {study_uid}: {e}"
                        )));
                        ctx.request_repaint();
                    }
                }
            }
        }
    }

    let _ = ui_tx.send(ScopeFetchMsg::QueryDone);
    ctx.request_repaint();
    match retrieval {
        // Querying is finished; closing the queue lets the retrieval thread
        // drain and announce `RetrieveDone`.
        Some((ret_tx, handle)) => {
            drop(ret_tx);
            let _ = handle.join();
        }
        None => {
            let _ = ui_tx.send(ScopeFetchMsg::RetrieveDone);
            ctx.request_repaint();
        }
    }
}

/// Start the retrieval pool: its workers drain the returned queue into the
/// temp folder, and it sends `RetrieveDone` once the queue is closed and
/// drained.
fn spawn_retrieval(
    backend: &Arc<dyn DicomBackend>,
    temp_guard: Arc<TempDirGuard>,
    cancel: &Arc<AtomicBool>,
    ui_tx: &Sender<ScopeFetchMsg>,
    ctx: &egui::Context,
) -> (Sender<RetrieveJob>, std::thread::JoinHandle<()>) {
    let (ret_tx, ret_rx) = std::sync::mpsc::channel::<RetrieveJob>();
    // ── Retrieval thread ──────────────────────────────────────────────────
    let r_backend = Arc::clone(backend);
    let r_tx = ui_tx.clone();
    let r_ctx = ctx.clone();
    let r_guard = temp_guard;
    let r_cancel = Arc::clone(cancel);
    // Items are discovered by the query below and streamed in, so there is no
    // complete list to hand to `get_instance_objects`. A pool of retrieval
    // workers draining the queue gets the same effect (plan-32 §4): the
    // backend's own parallelism applies, and its internal limit — the DIMSE
    // association semaphore — still bounds real concurrency.
    let workers = r_backend.retrieve_parallelism().max(1);
    let ret_rx = Arc::new(Mutex::new(ret_rx));
    let r_handle = std::thread::spawn(move || {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let (backend, tx, ctx, guard, cancel, rx) = (
                Arc::clone(&r_backend),
                r_tx.clone(),
                r_ctx.clone(),
                Arc::clone(&r_guard),
                Arc::clone(&r_cancel),
                Arc::clone(&ret_rx),
            );
            handles.push(std::thread::spawn(move || {
                loop {
                    // Hold the queue lock only to take one job, never across
                    // the retrieval itself.
                    let job = {
                        let queue = rx.lock().unwrap();
                        queue.recv()
                    };
                    let Ok(job) = job else { return };
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    backend.get_instance_files(&job, &mut |_, item, result| {
                        let placed = result
                            .map_err(|e| e.to_string())
                            .and_then(|src| place_in_temp(&src, &item.sop_uid, &guard.path));
                        match placed {
                            Ok(path) => {
                                let _ = tx.send(ScopeFetchMsg::Retrieved {
                                    sop_uid: item.sop_uid.clone(),
                                    path,
                                });
                            }
                            Err(e) => {
                                log::warn!("scope fetch retrieve {}: {e}", item.sop_uid);
                                let _ = tx.send(ScopeFetchMsg::RetrieveError {
                                    sop_uid: item.sop_uid.clone(),
                                    error: e,
                                });
                            }
                        }
                        ctx.request_repaint();
                    });
                }
            }));
        }
        // `RetrieveDone` must not be announced until every worker has stopped.
        for handle in handles {
            let _ = handle.join();
        }
        let _ = r_tx.send(ScopeFetchMsg::RetrieveDone);
        r_ctx.request_repaint();
    });
    (ret_tx, r_handle)
}

#[allow(clippy::too_many_arguments)]
fn query_instances(
    backend: &Arc<dyn DicomBackend>,
    study_uid: &str,
    series_uid: &str,
    modality: &str,
    ui_tx: &Sender<ScopeFetchMsg>,
    ret_tx: Option<&Sender<RetrieveJob>>,
    per_series: bool,
    ctx: &egui::Context,
) {
    match backend.query_instances(study_uid, series_uid, modality) {
        Ok(instances) => {
            let seeds = instances
                .iter()
                .map(|i| InstanceSeed {
                    sop_uid: i.sop_instance_uid.clone(),
                    sop_class_uid: i.sop_class_uid.clone(),
                    instance_number: i.instance_number.clone(),
                })
                .collect();
            let _ = ui_tx.send(ScopeFetchMsg::InstancesFound {
                study_uid: study_uid.to_owned(),
                series_uid: series_uid.to_owned(),
                instances: seeds,
            });
            ctx.request_repaint();
            let refs = instances
                .into_iter()
                .map(|i| {
                    RetrieveRef::new(study_uid, series_uid, i.sop_instance_uid, i.sop_class_uid)
                })
                .collect();
            queue_series(ret_tx, per_series, refs);
        }
        Err(e) => {
            let _ = ui_tx.send(ScopeFetchMsg::QueryError(format!(
                "Instances for series {series_uid}: {e}"
            )));
            ctx.request_repaint();
        }
    }
}

/// Put a retrieved file into the temp folder as `<sop>.dcm`. A scratch copy
/// the backend made for us is moved there; a backend's own file (filesystem
/// backend) is copied and left in place.
fn place_in_temp(src: &Path, sop_uid: &str, temp_dir: &Path) -> Result<PathBuf, String> {
    let safe_name: String = sop_uid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dest = temp_dir.join(format!("{safe_name}.dcm"));
    if is_scratch_retrieval(src) {
        // Both live under the OS temp directory, so this is normally a rename;
        // fall back to copy + delete across volumes.
        if std::fs::rename(src, &dest).is_err() {
            std::fs::copy(src, &dest).map_err(|e| format!("copy to temp folder: {e}"))?;
            let _ = std::fs::remove_file(src);
        }
    } else {
        std::fs::copy(src, &dest).map_err(|e| format!("copy to temp folder: {e}"))?;
    }
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch copy is the caller's to consume and must not pile up in the
    /// OS temp directory; a backend's own file must survive untouched.
    #[test]
    fn scratch_files_are_moved_and_archive_files_copied() {
        let base = std::env::temp_dir();
        let dir = base.join(format!("dicom-browser-scope-test-{}", uuid::Uuid::new_v4()));
        let temp_folder = dir.join("tab");
        std::fs::create_dir_all(&temp_folder).unwrap();

        let scratch = base.join(format!("{}.dcm", uuid::Uuid::new_v4()));
        std::fs::write(&scratch, b"scratch").unwrap();
        let placed = place_in_temp(&scratch, "1.2.3", &temp_folder).unwrap();
        assert_eq!(std::fs::read(&placed).unwrap(), b"scratch");
        assert!(!scratch.exists(), "scratch copy left behind");

        let archive_file = dir.join("CT001.dcm");
        std::fs::write(&archive_file, b"archive").unwrap();
        let placed = place_in_temp(&archive_file, "1.2.4", &temp_folder).unwrap();
        assert_eq!(std::fs::read(&placed).unwrap(), b"archive");
        assert!(archive_file.exists(), "archive file removed");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One study with series "A" (two instances) and "B" (one). Counts
    /// retrievals.
    struct Stub {
        retrievals: std::sync::atomic::AtomicUsize,
    }

    impl DicomBackend for Stub {
        fn name(&self) -> &str {
            "stub"
        }
        fn query_studies(
            &self,
            _: &crate::backend::StudyQuery,
        ) -> Result<Vec<crate::backend::Patient>, crate::backend::BackendError> {
            Ok(Vec::new())
        }
        fn query_series(
            &self,
            _: &str,
        ) -> Result<Vec<crate::backend::Series>, crate::backend::BackendError> {
            Ok(["A", "B"]
                .into_iter()
                .map(|uid| crate::backend::Series {
                    series_instance_uid: uid.to_owned(),
                    series_number: String::new(),
                    modality: "CT".to_owned(),
                    series_description: String::new(),
                    series_date: String::new(),
                    series_time: String::new(),
                    instances: Vec::new(),
                    attributes: Vec::new(),
                    number_of_series_related_instances: None,
                    load_state: Default::default(),
                })
                .collect())
        }
        fn query_instances(
            &self,
            _: &str,
            series: &str,
            _: &str,
        ) -> Result<Vec<crate::backend::Instance>, crate::backend::BackendError> {
            let n = if series == "A" { 2 } else { 1 };
            Ok((1..=n)
                .map(|k| crate::backend::Instance {
                    sop_instance_uid: format!("{series}.{k}"),
                    sop_class_uid: String::new(),
                    instance_number: k.to_string(),
                    attributes: Vec::new(),
                })
                .collect())
        }
        fn get_instance_files(
            &self,
            _: &[RetrieveRef],
            _: &mut crate::backend::OnBatchResult<'_, PathBuf>,
        ) {
            self.retrievals.fetch_add(1, Ordering::Relaxed);
        }
        fn store_instance(&self, _: &Path) -> Result<(), crate::backend::BackendError> {
            Ok(())
        }
        fn store_instance_object(
            &self,
            _: &dicom_object::DefaultDicomObject,
        ) -> Result<(), crate::backend::BackendError> {
            Ok(())
        }
    }

    /// The selection tab's fetch walks the hierarchy but retrieves nothing,
    /// and reports retrieval finished right after the query.
    #[test]
    fn query_only_fetch_retrieves_nothing() {
        let stub = Arc::new(Stub {
            retrievals: Default::default(),
        });
        let (tx, rx) = std::sync::mpsc::channel();
        run_scope_fetch(
            Arc::clone(&stub) as Arc<dyn DicomBackend>,
            ScopeSpec::Studies(vec!["ST".to_owned()]),
            FetchMode::QueryOnly,
            Arc::new(AtomicBool::new(false)),
            tx,
            egui::Context::default(),
        );
        let msgs: Vec<ScopeFetchMsg> = rx.try_iter().collect();
        assert_eq!(stub.retrievals.load(Ordering::Relaxed), 0);
        let found: usize = msgs
            .iter()
            .map(|m| match m {
                ScopeFetchMsg::InstancesFound { instances, .. } => instances.len(),
                _ => 0,
            })
            .sum();
        assert_eq!(found, 3);
        let tail: Vec<&str> = msgs
            .iter()
            .rev()
            .take(2)
            .map(|m| match m {
                ScopeFetchMsg::QueryDone => "query",
                ScopeFetchMsg::RetrieveDone => "retrieve",
                _ => "other",
            })
            .collect();
        assert_eq!(tail, ["retrieve", "query"]);
    }
}
