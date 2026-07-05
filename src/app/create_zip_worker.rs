//! Background worker for the "Create Zip file…" tab.
//!
//! Runs two jobs that overlap in time:
//!   * **Query** – walk the DICOM hierarchy below the selected scope (series and
//!     instances), streaming each discovered level back to the tab so the
//!     checkbox tree fills in incrementally.
//!   * **Retrieve** – as instances are discovered they are fed to a second
//!     thread that pulls each Part-10 file (via the backend) into the tab's
//!     temporary folder. Retrieval is sequential to stay friendly to DIMSE
//!     peers (one association at a time), but it runs in parallel with querying.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use crate::app::TempDirGuard;
use crate::backend::DicomBackend;
use crate::ui::create_zip_tab::{InstanceSeed, SeriesSeed, ZipMsg};

/// What to query / retrieve.
pub enum ZipWorkerScope {
    /// Patient or study scope: query series + instances for these study UIDs.
    Studies(Vec<String>),
    /// Series scope: `(study_uid, series_uid, modality)` — query instances only.
    Series(Vec<(String, String, String)>),
    /// Instance scope: `(study_uid, series_uid, sop_uid, sop_class_uid)` — retrieve directly.
    Instances(Vec<(String, String, String, String)>),
}

/// One instance to retrieve into the temp folder.
struct RetrieveItem {
    study_uid: String,
    series_uid: String,
    sop_uid: String,
    sop_class_uid: String,
}

pub fn run_zip_worker(
    backend: Arc<dyn DicomBackend>,
    scope: ZipWorkerScope,
    temp_guard: Arc<TempDirGuard>,
    cancel: Arc<AtomicBool>,
    ui_tx: Sender<ZipMsg>,
    ctx: egui::Context,
) {
    let (ret_tx, ret_rx) = std::sync::mpsc::channel::<RetrieveItem>();

    // ── Retrieval thread ──────────────────────────────────────────────────
    let r_backend = Arc::clone(&backend);
    let r_tx = ui_tx.clone();
    let r_ctx = ctx.clone();
    let r_guard = Arc::clone(&temp_guard);
    let r_cancel = Arc::clone(&cancel);
    let r_handle = std::thread::spawn(move || {
        for item in ret_rx {
            if r_cancel.load(Ordering::Relaxed) {
                break;
            }
            match retrieve_one(&r_backend, &item, &r_guard.path) {
                Ok(path) => {
                    let _ = r_tx.send(ZipMsg::Retrieved {
                        sop_uid: item.sop_uid,
                        path,
                    });
                }
                Err(e) => {
                    log::warn!("create_zip retrieve {}: {e}", item.sop_uid);
                    let _ = r_tx.send(ZipMsg::RetrieveError {
                        sop_uid: item.sop_uid,
                        error: e,
                    });
                }
            }
            r_ctx.request_repaint();
        }
        let _ = r_tx.send(ZipMsg::RetrieveDone);
        r_ctx.request_repaint();
    });

    // ── Query (on this thread) ────────────────────────────────────────────
    match scope {
        ZipWorkerScope::Instances(items) => {
            for (study_uid, series_uid, sop_uid, sop_class_uid) in items {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let _ = ret_tx.send(RetrieveItem {
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                });
            }
        }
        ZipWorkerScope::Series(targets) => {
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
                    &ret_tx,
                    &ctx,
                );
            }
        }
        ZipWorkerScope::Studies(study_uids) => {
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
                        let _ = ui_tx.send(ZipMsg::SeriesFound {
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
                                &ret_tx,
                                &ctx,
                            );
                        }
                    }
                    Err(e) => {
                        let _ =
                            ui_tx.send(ZipMsg::QueryError(format!("Series for {study_uid}: {e}")));
                        ctx.request_repaint();
                    }
                }
            }
        }
    }

    // Querying is finished; closing the queue lets the retrieval thread drain
    // and finish.
    drop(ret_tx);
    let _ = ui_tx.send(ZipMsg::QueryDone);
    ctx.request_repaint();
    let _ = r_handle.join();
}

fn query_instances(
    backend: &Arc<dyn DicomBackend>,
    study_uid: &str,
    series_uid: &str,
    modality: &str,
    ui_tx: &Sender<ZipMsg>,
    ret_tx: &Sender<RetrieveItem>,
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
            let _ = ui_tx.send(ZipMsg::InstancesFound {
                study_uid: study_uid.to_owned(),
                series_uid: series_uid.to_owned(),
                instances: seeds,
            });
            ctx.request_repaint();
            for i in instances {
                let _ = ret_tx.send(RetrieveItem {
                    study_uid: study_uid.to_owned(),
                    series_uid: series_uid.to_owned(),
                    sop_uid: i.sop_instance_uid,
                    sop_class_uid: i.sop_class_uid,
                });
            }
        }
        Err(e) => {
            let _ = ui_tx.send(ZipMsg::QueryError(format!(
                "Instances for series {series_uid}: {e}"
            )));
            ctx.request_repaint();
        }
    }
}

/// Retrieve one instance and copy it into the temp folder as `<sop>.dcm`.
fn retrieve_one(
    backend: &Arc<dyn DicomBackend>,
    item: &RetrieveItem,
    temp_dir: &std::path::Path,
) -> Result<PathBuf, String> {
    let src = backend
        .get_instance(
            &item.study_uid,
            &item.series_uid,
            &item.sop_uid,
            &item.sop_class_uid,
        )
        .map_err(|e| e.to_string())?;

    let safe_name: String = item
        .sop_uid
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
    std::fs::copy(&src, &dest).map_err(|e| format!("copy to temp folder: {e}"))?;
    Ok(dest)
}
