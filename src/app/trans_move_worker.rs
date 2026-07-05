//! Trans-Move background worker — performs the transfer described by a
//! [`TransMoveSpec`], reporting progress over a channel to the dialog.
//!
//! Invoked from `app::trans_move` (never from the dialog), so it lives in `app`
//! and may use `egui::Context` for repaint requests. The data types it operates
//! on are shared with the dialog and live in `backend::trans_move`.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Sender},
};
use std::time::Duration;

use dicom_object::open_file as dicom_open_file;

use crate::backend::trans_move::{
    LocalTransMoveInstance, LocalTransMoveSeries, TransMoveInstance, TransMoveSeries,
    TransMoveSource, TransMoveSpec, TransMoveTransport, TransMoveUpdate,
};
use crate::backend::{
    CMovePushScope, DicomBackend, Instance, SendRsScope, SendRsStatus, Series, new_transaction_uid,
};

/// Spawn the trans-move worker on a new thread.
pub fn spawn_trans_move_worker(
    source: TransMoveSource,
    target: Option<Arc<dyn DicomBackend>>,
    spec: TransMoveSpec,
    transport: TransMoveTransport,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_trans_move(
                source,
                target,
                spec,
                transport,
                cancel,
                tx.clone(),
                ctx.clone(),
            );
        }));
        if let Err(e) = result {
            let msg = if let Some(s) = e.downcast_ref::<&str>() {
                s.to_string()
            } else if let Some(s) = e.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_owned()
            };
            let _ = tx.send(TransMoveUpdate::Log {
                message: format!("Internal error (panic): {msg}"),
                is_error: true,
            });
            let _ = tx.send(TransMoveUpdate::Done {
                total_done: 0,
                total_errors: 1,
            });
            ctx.request_repaint();
        }
    });
}

fn run_trans_move(
    source: TransMoveSource,
    target: Option<Arc<dyn DicomBackend>>,
    spec: TransMoveSpec,
    transport: TransMoveTransport,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    match transport {
        TransMoveTransport::Direct => match source {
            TransMoveSource::Backend(src) => {
                run_backend_trans_move(src, target.unwrap(), spec, cancel, tx, ctx);
            }
            TransMoveSource::LocalFiles(series_list) => {
                run_local_send(target.unwrap(), series_list, cancel, tx, ctx);
            }
        },
        TransMoveTransport::CMovePush { destination_aet } => {
            if let TransMoveSource::Backend(src) = source {
                run_cmove_push(src, spec, destination_aet, cancel, tx, ctx);
            }
        }
        TransMoveTransport::SendRsPush { destination_url } => {
            if let TransMoveSource::Backend(src) = source {
                run_send_rs_push(src, spec, destination_url, cancel, tx, ctx);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Direct mode worker
// ---------------------------------------------------------------------------

fn transfer_instance_from_backend(
    source: &dyn DicomBackend,
    target: &dyn DicomBackend,
    study_uid: &str,
    series_uid: &str,
    inst: &TransMoveInstance,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let delays_ms: &[u64] = &[
        500, 1_000, 2_000, 4_000, 4_000, 4_000, 4_000, 4_000, 4_000, 4_000, 4_000, 4_000, 4_000,
        4_000, 4_000,
    ];
    let mut last_err = String::new();
    for (attempt, &wait_ms) in std::iter::once(&0u64).chain(delays_ms.iter()).enumerate() {
        if attempt > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".to_owned());
            }
            std::thread::sleep(Duration::from_millis(wait_ms));
        }
        match source.get_instance_object(study_uid, series_uid, &inst.sop_uid, &inst.sop_class_uid)
        {
            Ok(obj) => {
                return target
                    .store_instance_object(&obj)
                    .map_err(|e| format!("store: {e}"));
            }
            Err(e) => {
                last_err = e.to_string();
                if !last_err.contains("association") {
                    break;
                }
            }
        }
    }
    Err(format!("retrieve: {last_err}"))
}

fn transfer_local_instance(
    target: &dyn DicomBackend,
    inst: &LocalTransMoveInstance,
) -> Result<(), String> {
    let obj =
        dicom_open_file(&inst.path).map_err(|e| format!("open {}: {e}", inst.path.display()))?;
    target
        .store_instance_object(&obj)
        .map_err(|e| format!("store: {e}"))
}

fn run_backend_trans_move(
    source: Arc<dyn DicomBackend>,
    target: Arc<dyn DicomBackend>,
    spec: TransMoveSpec,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    let mut total_done = 0usize;
    let mut total_errors = 0usize;

    'studies: for study in &spec.studies {
        if cancel.load(Ordering::Relaxed) {
            break 'studies;
        }

        let series_list: Vec<TransMoveSeries> = if study.series.is_empty() {
            match source.query_series(&study.study_uid) {
                Ok(vec) => vec.into_iter().map(series_to_spec).collect(),
                Err(e) => {
                    let _ = tx.send(TransMoveUpdate::Log {
                        message: format!("Error querying series for {}: {e}", study.study_uid),
                        is_error: true,
                    });
                    ctx.request_repaint();
                    total_errors += 1;
                    continue 'studies;
                }
            }
        } else {
            study.series.clone()
        };

        for series in &series_list {
            if cancel.load(Ordering::Relaxed) {
                break 'studies;
            }

            let instances: Vec<TransMoveInstance> = if series.instances.is_empty() {
                match source.query_instances(&study.study_uid, &series.series_uid, "") {
                    Ok(vec) => vec.into_iter().map(instance_to_spec).collect(),
                    Err(e) => {
                        let _ = tx.send(TransMoveUpdate::Log {
                            message: format!(
                                "Error querying instances for series {}: {e}",
                                series.series_uid
                            ),
                            is_error: true,
                        });
                        ctx.request_repaint();
                        total_errors += 1;
                        continue;
                    }
                }
            } else {
                series.instances.clone()
            };

            let total_in_series = instances.len();
            let _ = tx.send(TransMoveUpdate::SeriesStart {
                label: series.series_label.clone(),
                total: total_in_series,
            });
            ctx.request_repaint();

            struct InstResult {
                number: String,
                error: Option<String>,
            }

            let workers = 8usize.min(total_in_series.max(1));
            let (inst_tx, inst_rx) = mpsc::channel::<TransMoveInstance>();
            let inst_rx = Arc::new(Mutex::new(inst_rx));
            let (res_tx, res_rx) = mpsc::channel::<InstResult>();

            for _ in 0..workers {
                let inst_rx = Arc::clone(&inst_rx);
                let res_tx = res_tx.clone();
                let source = Arc::clone(&source);
                let target = Arc::clone(&target);
                let study_uid = study.study_uid.clone();
                let series_uid = series.series_uid.clone();
                let cancel = Arc::clone(&cancel);
                std::thread::spawn(move || {
                    loop {
                        let inst = { inst_rx.lock().unwrap().recv() };
                        let inst = match inst {
                            Ok(i) => i,
                            Err(_) => return,
                        };
                        let error = if cancel.load(Ordering::Relaxed) {
                            Some("cancelled".to_owned())
                        } else {
                            transfer_instance_from_backend(
                                &*source,
                                &*target,
                                &study_uid,
                                &series_uid,
                                &inst,
                                &cancel,
                            )
                            .err()
                        };
                        let _ = res_tx.send(InstResult {
                            number: inst.instance_number,
                            error,
                        });
                    }
                });
            }
            drop(res_tx);

            for inst in instances {
                let _ = inst_tx.send(inst);
            }
            drop(inst_tx);

            let mut done_in_series = 0usize;
            #[allow(clippy::explicit_counter_loop)]
            for res in res_rx {
                done_in_series += 1;
                let is_error = res.error.is_some();
                if is_error {
                    total_errors += 1;
                } else {
                    total_done += 1;
                }
                let _ = tx.send(TransMoveUpdate::InstanceDone {
                    number: res.number,
                    done_in_series,
                    total_in_series,
                    is_error,
                    message: res.error.unwrap_or_default(),
                });
                ctx.request_repaint();
            }

            if cancel.load(Ordering::Relaxed) {
                break 'studies;
            }
        }
    }

    let _ = tx.send(TransMoveUpdate::Done {
        total_done,
        total_errors,
    });
    ctx.request_repaint();
}

fn run_local_send(
    target: Arc<dyn DicomBackend>,
    series_list: Vec<LocalTransMoveSeries>,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    let mut total_done = 0usize;
    let mut total_errors = 0usize;

    for series in &series_list {
        if cancel.load(Ordering::Relaxed) {
            break;
        }

        let total_in_series = series.instances.len();
        let _ = tx.send(TransMoveUpdate::SeriesStart {
            label: series.series_label.clone(),
            total: total_in_series,
        });
        ctx.request_repaint();

        for (index, inst) in series.instances.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }

            let error = transfer_local_instance(&*target, inst).err();
            let is_error = error.is_some();
            if is_error {
                total_errors += 1;
            } else {
                total_done += 1;
            }

            let _ = tx.send(TransMoveUpdate::InstanceDone {
                number: inst.instance_number.clone(),
                done_in_series: index + 1,
                total_in_series,
                is_error,
                message: error.unwrap_or_default(),
            });
            ctx.request_repaint();
        }
    }

    let _ = tx.send(TransMoveUpdate::Done {
        total_done,
        total_errors,
    });
    ctx.request_repaint();
}

// ---------------------------------------------------------------------------
// C-MOVE Push worker
// ---------------------------------------------------------------------------

fn run_cmove_push(
    source: Arc<dyn DicomBackend>,
    spec: TransMoveSpec,
    destination_aet: String,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    let capable = source
        .as_cmove_push_capable()
        .expect("C-MOVE Push dispatched but source is not CMovePushCapable");
    let mut total_done = 0usize;
    let mut total_errors = 0usize;

    'studies: for study in &spec.studies {
        if cancel.load(Ordering::Relaxed) {
            break 'studies;
        }

        let series_list: Vec<TransMoveSeries> = if study.series.is_empty() {
            match source.query_series(&study.study_uid) {
                Ok(vec) => vec.into_iter().map(series_to_spec).collect(),
                Err(e) => {
                    let _ = tx.send(TransMoveUpdate::Log {
                        message: format!(
                            "C-MOVE Push: error querying series for {}: {e}",
                            study.study_uid
                        ),
                        is_error: true,
                    });
                    ctx.request_repaint();
                    total_errors += 1;
                    continue 'studies;
                }
            }
        } else {
            study.series.clone()
        };

        for series in &series_list {
            if cancel.load(Ordering::Relaxed) {
                break 'studies;
            }

            let scope = CMovePushScope {
                study_uid: study.study_uid.clone(),
                series_uid: Some(series.series_uid.clone()),
                sop_uid: None,
            };
            let label = series.series_label.clone();
            let _ = tx.send(TransMoveUpdate::Log {
                message: format!("▶ C-MOVE Push: {label} → {destination_aet}"),
                is_error: false,
            });
            ctx.request_repaint();

            let tx2 = tx.clone();
            let ctx2 = ctx.clone();
            let label2 = label.clone();
            let result = capable.cmove_push(&scope, &destination_aet, &mut |p| {
                let _ = tx2.send(TransMoveUpdate::ServerPushProgress {
                    label: label2.clone(),
                    completed: p.completed,
                    failed: p.failed,
                    warning: p.warning,
                    remaining: p.remaining,
                });
                ctx2.request_repaint();
            });
            match result {
                Ok(()) => {
                    total_done += 1;
                }
                Err(e) => {
                    total_errors += 1;
                    let _ = tx.send(TransMoveUpdate::Log {
                        message: format!("  ✗ C-MOVE Push error for {label}: {e}"),
                        is_error: true,
                    });
                    ctx.request_repaint();
                }
            }
        }
    }

    let _ = tx.send(TransMoveUpdate::Done {
        total_done,
        total_errors,
    });
    ctx.request_repaint();
}

// ---------------------------------------------------------------------------
// SEND-RS Push worker
// ---------------------------------------------------------------------------

fn run_send_rs_push(
    source: Arc<dyn DicomBackend>,
    spec: TransMoveSpec,
    destination_url: String,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    let capable = source
        .as_send_rs_capable()
        .expect("SEND-RS Push dispatched but source is not SendRsCapable");
    let mut total_done = 0usize;
    let mut total_errors = 0usize;

    'studies: for study in &spec.studies {
        if cancel.load(Ordering::Relaxed) {
            break 'studies;
        }

        // Determine scope variant as owned strings, reconstructed fresh each time needed.
        // Single-series, single-instance → Instances scope; single-series → Series scope; else Studies.
        let study_uid_owned = study.study_uid.clone();
        let scope_series_uid: Option<String> = if study.series.len() == 1 {
            Some(study.series[0].series_uid.clone())
        } else {
            None
        };
        let is_single_instance = study.series.len() == 1 && study.series[0].instances.len() == 1;

        let make_scope = || -> SendRsScope<'_> {
            match (&scope_series_uid, is_single_instance) {
                (Some(series_uid), true) => SendRsScope::Instances {
                    study_uid: &study_uid_owned,
                    series_uid,
                },
                (Some(_), false) => SendRsScope::Series {
                    study_uid: &study_uid_owned,
                },
                (None, _) => SendRsScope::Studies,
            }
        };

        let label: String = if is_single_instance {
            let s = &study.series[0];
            format!("Instance {} in {}", s.instances[0].sop_uid, s.series_label)
        } else if let Some(s) = study.series.first().filter(|_| study.series.len() == 1) {
            s.series_label.clone()
        } else {
            format!("Study {}", study.study_uid)
        };

        let tx_uid = new_transaction_uid();
        let _ = tx.send(TransMoveUpdate::Log {
            message: format!("▶ SEND-RS Push: {label} → {destination_url}"),
            is_error: false,
        });
        ctx.request_repaint();

        let post_result = capable.post_send_request(make_scope(), &tx_uid, &destination_url, &[]);
        let initial = match post_result {
            Ok(r) => r,
            Err(e) => {
                total_errors += 1;
                let _ = tx.send(TransMoveUpdate::Log {
                    message: format!("  ✗ SEND-RS POST error for {label}: {e}"),
                    is_error: true,
                });
                ctx.request_repaint();
                continue 'studies;
            }
        };

        // Emit initial progress.
        let _ = tx.send(TransMoveUpdate::ServerPushProgress {
            label: label.clone(),
            completed: initial.completed,
            failed: initial.failed,
            warning: initial.warning,
            remaining: initial.remaining,
        });
        ctx.request_repaint();

        // Check if already terminal.
        if !matches!(initial.status, SendRsStatus::Pending) {
            if matches!(
                initial.status,
                SendRsStatus::Success | SendRsStatus::Warning
            ) {
                total_done += 1;
            } else {
                total_errors += 1;
            }
            continue 'studies;
        }

        let poll_secs = initial.retry_after.unwrap_or(5).clamp(2, 30);

        // Polling loop.
        loop {
            if cancel.load(Ordering::Relaxed) {
                break;
            }

            std::thread::sleep(Duration::from_secs(poll_secs));

            if cancel.load(Ordering::Relaxed) {
                break;
            }

            let poll_result = capable.get_send_result(make_scope(), &tx_uid);
            match poll_result {
                Err(e) => {
                    total_errors += 1;
                    let _ = tx.send(TransMoveUpdate::Log {
                        message: format!("  ✗ SEND-RS poll error for {label}: {e}"),
                        is_error: true,
                    });
                    ctx.request_repaint();
                    break;
                }
                Ok(r) => {
                    let _ = tx.send(TransMoveUpdate::ServerPushProgress {
                        label: label.clone(),
                        completed: r.completed,
                        failed: r.failed,
                        warning: r.warning,
                        remaining: r.remaining,
                    });
                    ctx.request_repaint();

                    match r.status {
                        SendRsStatus::Pending => continue,
                        SendRsStatus::Success => {
                            total_done += 1;
                            break;
                        }
                        SendRsStatus::Warning => {
                            total_done += 1;
                            break;
                        }
                        SendRsStatus::Failure => {
                            total_errors += 1;
                            break;
                        }
                    }
                }
            }
        }
    }

    let _ = tx.send(TransMoveUpdate::Done {
        total_done,
        total_errors,
    });
    ctx.request_repaint();
}

// ---------------------------------------------------------------------------
// Conversion helpers
// ---------------------------------------------------------------------------

fn series_to_spec(s: Series) -> TransMoveSeries {
    let label = if s.series_description.is_empty() {
        format!("[{}] #{}", s.modality, s.series_number)
    } else {
        format!(
            "[{}] {} – {}",
            s.modality, s.series_number, s.series_description
        )
    };
    TransMoveSeries {
        series_uid: s.series_instance_uid,
        series_label: label,
        instances: Vec::new(),
    }
}

fn instance_to_spec(i: Instance) -> TransMoveInstance {
    TransMoveInstance {
        sop_uid: i.sop_instance_uid,
        sop_class_uid: i.sop_class_uid,
        instance_number: i.instance_number,
    }
}
