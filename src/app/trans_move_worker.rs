//! Trans-Move background worker — performs the transfer described by a
//! [`TransMoveSpec`], reporting progress over a channel to the dialog.
//!
//! Invoked from `app::trans_move` (never from the dialog), so it lives in `app`
//! and may use `egui::Context` for repaint requests. The data types it operates
//! on are shared with the dialog and live in `backend::trans_move`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Sender},
};
use std::time::Duration;

use dicom_object::{DefaultDicomObject, open_file as dicom_open_file};

use crate::backend::trans_move::{
    InstanceRef, Shard, ShardInstance, TransMoveInstance, TransMoveSeries, TransMoveSource,
    TransMoveSpec, TransMoveStudy, TransMoveTransport, TransMoveUpdate, chunk_into_shards,
    phase_label,
};
use crate::backend::{
    BackendError, CMovePushScope, DicomBackend, Instance, SendRsScope, SendRsStatus, Series,
    StoreItem, StoreOutcome, StoreShardError, is_retryable_transfer_error, new_transaction_uid,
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
        TransMoveTransport::Direct => {
            run_direct_send(source, target.unwrap(), spec, cancel, tx, ctx);
        }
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
// Direct mode worker — batched, parallel shard engine (plan-10)
//
// The transfer is split into shards (≤ chunk_size instances of one SOP class,
// one association each), grouped into ordered phases (images → RTStruct →
// RTPlan → RTDose) with a barrier between phases, and each phase is drained by
// a pool of `store_parallelism` workers sharing one queue.
// ---------------------------------------------------------------------------

/// Backoff ladder shared by the just-in-time retrieve retry and the shard
/// reschedule on a transient association rejection.
const RETRY_DELAYS_MS: &[u64] = &[
    500, 1_000, 2_000, 4_000, 4_000, 4_000, 4_000, 4_000, 4_000, 4_000, 4_000, 4_000, 4_000, 4_000,
    4_000,
];

struct InstResult {
    number: String,
    modality: String,
    error: Option<String>,
}

/// Retrieve one instance from the source backend, retrying transient
/// association-level failures (source PACS momentarily out of slots).
fn retrieve_with_retry(
    source: &dyn DicomBackend,
    study_uid: &str,
    series_uid: &str,
    sop_uid: &str,
    sop_class_uid: &str,
    cancel: &AtomicBool,
) -> Result<DefaultDicomObject, String> {
    let mut last_err = String::new();
    for (attempt, &wait_ms) in std::iter::once(&0u64)
        .chain(RETRY_DELAYS_MS.iter())
        .enumerate()
    {
        if attempt > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".to_owned());
            }
            std::thread::sleep(Duration::from_millis(wait_ms));
        }
        match source.get_instance_object(study_uid, series_uid, sop_uid, sop_class_uid) {
            Ok(obj) => return Ok(obj),
            Err(e) => {
                last_err = e.to_string();
                if !is_retryable_transfer_error(&last_err) {
                    break;
                }
            }
        }
    }
    Err(format!("retrieve: {last_err}"))
}

/// Materialise one shard instance into a [`StoreItem`] just before its C-STORE.
fn fetch_shard_item(
    source: Option<&Arc<dyn DicomBackend>>,
    si: &ShardInstance,
    cancel: &AtomicBool,
) -> StoreItem {
    let object = if cancel.load(Ordering::Relaxed) {
        Err("cancelled".to_owned())
    } else {
        match &si.instance_ref {
            InstanceRef::Path(path) => {
                dicom_open_file(path).map_err(|e| format!("open {}: {e}", path.display()))
            }
            InstanceRef::Remote {
                study_uid,
                series_uid,
                sop_uid,
                sop_class_uid,
            } => {
                let source = source.expect("remote shard instance without a source backend");
                retrieve_with_retry(
                    &**source,
                    study_uid,
                    series_uid,
                    sop_uid,
                    sop_class_uid,
                    cancel,
                )
            }
        }
    };
    StoreItem {
        number: si.instance_number.clone(),
        object,
    }
}

/// Send one shard, rescheduling it with exponential backoff while the target
/// rejects the association transiently (`StoreShardError::Retryable` is only
/// returned before any per-instance outcome, so a retry never double-counts).
fn run_shard(
    source: Option<&Arc<dyn DicomBackend>>,
    target: &dyn DicomBackend,
    shard: &Shard,
    cancel: &AtomicBool,
    res_tx: &Sender<InstResult>,
) {
    let proposed_ts: Vec<String> = shard.transfer_syntax.iter().cloned().collect();
    let mut last_err = String::new();
    for (attempt, &wait_ms) in std::iter::once(&0u64)
        .chain(RETRY_DELAYS_MS.iter())
        .enumerate()
    {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(wait_ms));
        }
        if cancel.load(Ordering::Relaxed) {
            last_err = "cancelled".to_owned();
            break;
        }

        let mut reported = 0usize;
        let mut items = shard
            .instances
            .iter()
            .map(|si| fetch_shard_item(source, si, cancel));
        let result = target.store_shard(
            &shard.sop_class_uid,
            &proposed_ts,
            &mut items,
            &mut |o: StoreOutcome| {
                reported += 1;
                let _ = res_tx.send(InstResult {
                    number: o.number,
                    modality: shard.modality.clone(),
                    error: o.error,
                });
            },
        );
        match result {
            Ok(()) => return,
            Err(StoreShardError::Retryable(e)) if reported == 0 => {
                // Target momentarily out of association slots — reschedule.
                last_err = e;
            }
            Err(StoreShardError::Retryable(e)) | Err(StoreShardError::Fatal(BackendError(e))) => {
                // Hard failure mid-shard: instances not yet reported were not
                // stored; account for them here.
                for si in shard.instances.iter().skip(reported) {
                    let _ = res_tx.send(InstResult {
                        number: si.instance_number.clone(),
                        modality: shard.modality.clone(),
                        error: Some(format!("store: {e}")),
                    });
                }
                return;
            }
        }
    }
    // Backoff ladder exhausted (or cancelled) without opening an association.
    let error = if last_err == "cancelled" {
        last_err
    } else {
        format!("store: {last_err}")
    };
    for si in &shard.instances {
        let _ = res_tx.send(InstResult {
            number: si.instance_number.clone(),
            modality: shard.modality.clone(),
            error: Some(error.clone()),
        });
    }
}

/// Read SOP Class UID and transfer syntax from a local file's meta header
/// without parsing the dataset body.
fn read_local_meta(path: &std::path::Path) -> Result<(String, String), String> {
    use dicom_object::OpenFileOptions;
    let obj = OpenFileOptions::new()
        .read_until(dicom_core::Tag(0x0008, 0x0000))
        .open_file(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let meta = obj.meta();
    Ok((
        meta.media_storage_sop_class_uid().trim().to_owned(),
        meta.transfer_syntax().trim().to_owned(),
    ))
}

/// Build all shards for the transfer, reporting query/parse failures as they
/// are found. Returns the shards plus the number of instances already failed.
fn build_shards(
    source: &TransMoveSource,
    spec: &TransMoveSpec,
    chunk_size: usize,
    cancel: &AtomicBool,
    tx: &Sender<TransMoveUpdate>,
    ctx: &egui::Context,
) -> (Vec<Shard>, usize) {
    let mut shards: Vec<Shard> = Vec::new();
    let mut failed = 0usize;

    match source {
        TransMoveSource::Backend(src) => {
            'studies: for study in &spec.studies {
                if cancel.load(Ordering::Relaxed) {
                    break 'studies;
                }
                let series_list: Vec<TransMoveSeries> = if study.series.is_empty() {
                    match src.query_series(&study.study_uid) {
                        Ok(vec) => vec.into_iter().map(series_to_spec).collect(),
                        Err(e) => {
                            let _ = tx.send(TransMoveUpdate::Log {
                                message: format!(
                                    "Error querying series for {}: {e}",
                                    study.study_uid
                                ),
                                is_error: true,
                            });
                            ctx.request_repaint();
                            failed += 1;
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
                        match src.query_instances(&study.study_uid, &series.series_uid, "") {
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
                                failed += 1;
                                continue;
                            }
                        }
                    } else {
                        series.instances.clone()
                    };

                    // A local-file source (filesystem backend) resolves every
                    // instance's on-disk path in one index query; the shard
                    // workers then open the files directly instead of going
                    // through one backend retrieve (with its own DB round-trip)
                    // per instance. Remote backends return None and keep the
                    // just-in-time retrieve path.
                    let local_paths: Option<HashMap<String, PathBuf>> = src
                        .local_series_paths(&study.study_uid, &series.series_uid)
                        .map(|v| v.into_iter().collect());

                    let items: Vec<(String, ShardInstance)> = instances
                        .into_iter()
                        .map(|i| {
                            let instance_ref = match local_paths
                                .as_ref()
                                .and_then(|paths| paths.get(&i.sop_uid))
                            {
                                Some(path) => InstanceRef::Path(path.clone()),
                                None => InstanceRef::Remote {
                                    study_uid: study.study_uid.clone(),
                                    series_uid: series.series_uid.clone(),
                                    sop_uid: i.sop_uid,
                                    sop_class_uid: i.sop_class_uid.clone(),
                                },
                            };
                            (
                                i.sop_class_uid,
                                ShardInstance {
                                    instance_ref,
                                    instance_number: i.instance_number,
                                },
                            )
                        })
                        .collect();
                    shards.extend(chunk_into_shards(
                        &series.series_label,
                        &series.modality,
                        None,
                        items,
                        chunk_size,
                    ));
                }
            }
        }
        TransMoveSource::LocalFiles(series_list) => {
            'series: for series in series_list {
                if cancel.load(Ordering::Relaxed) {
                    break 'series;
                }
                // Sub-group by transfer syntax so each shard stays homogeneous
                // and negotiates the files' actual encoding (plan-10 §7).
                let mut ts_groups: Vec<(String, Vec<(String, ShardInstance)>)> = Vec::new();
                for inst in &series.instances {
                    match read_local_meta(&inst.path) {
                        Ok((sop_class_uid, ts)) => {
                            let item = (
                                sop_class_uid,
                                ShardInstance {
                                    instance_ref: InstanceRef::Path(inst.path.clone()),
                                    instance_number: inst.instance_number.clone(),
                                },
                            );
                            match ts_groups.iter_mut().find(|(t, _)| *t == ts) {
                                Some((_, list)) => list.push(item),
                                None => ts_groups.push((ts, vec![item])),
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(TransMoveUpdate::Log {
                                message: format!("  ✗ #{}: {e}", inst.instance_number),
                                is_error: true,
                            });
                            ctx.request_repaint();
                            failed += 1;
                        }
                    }
                }
                for (ts, items) in ts_groups {
                    shards.extend(chunk_into_shards(
                        &series.series_label,
                        &series.modality,
                        Some(&ts),
                        items,
                        chunk_size,
                    ));
                }
            }
        }
    }

    (shards, failed)
}

fn run_direct_send(
    source: TransMoveSource,
    target: Arc<dyn DicomBackend>,
    spec: TransMoveSpec,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    let mut total_done = 0usize;
    let mut total_errors = 0usize;

    let chunk_size = target.store_chunk_size().max(1);
    let (shards, failed) = build_shards(&source, &spec, chunk_size, &cancel, &tx, &ctx);
    total_errors += failed;

    let source_backend: Option<Arc<dyn DicomBackend>> = match &source {
        TransMoveSource::Backend(b) => Some(Arc::clone(b)),
        TransMoveSource::LocalFiles(_) => None,
    };

    // Group shards into ordered phases; the barrier between phases guarantees
    // that all images arrive before RTStruct, before RTPlan, before RTDose.
    let mut phases: [Vec<Shard>; 4] = Default::default();
    for s in shards {
        phases[s.order_rank.min(3) as usize].push(s);
    }

    for (rank, phase) in phases.into_iter().enumerate() {
        if phase.is_empty() {
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            break;
        }

        let phase_total: usize = phase.iter().map(|s| s.instances.len()).sum();
        let mut series_labels: Vec<&str> = Vec::new();
        for s in &phase {
            if !series_labels.contains(&s.series_label.as_str()) {
                series_labels.push(&s.series_label);
            }
        }
        let label = if series_labels.len() == 1 {
            series_labels[0].to_owned()
        } else {
            format!(
                "{} — {} series",
                phase_label(rank as u8),
                series_labels.len()
            )
        };
        let _ = tx.send(TransMoveUpdate::SeriesStart {
            label,
            total: phase_total,
        });
        if series_labels.len() > 1 {
            for l in &series_labels {
                let _ = tx.send(TransMoveUpdate::Log {
                    message: format!("  • {l}"),
                    is_error: false,
                });
            }
        }
        ctx.request_repaint();

        // One queue drained by a pool of `store_parallelism` workers; each
        // shard occupies one association, so the pool size and the backend's
        // association semaphore share the same limit.
        let pool = target.store_parallelism().max(1).min(phase.len());
        let (shard_tx, shard_rx) = mpsc::channel::<Shard>();
        let shard_rx = Arc::new(Mutex::new(shard_rx));
        let (res_tx, res_rx) = mpsc::channel::<InstResult>();

        for _ in 0..pool {
            let shard_rx = Arc::clone(&shard_rx);
            let res_tx = res_tx.clone();
            let source = source_backend.clone();
            let target = Arc::clone(&target);
            let cancel = Arc::clone(&cancel);
            std::thread::spawn(move || {
                loop {
                    let shard = { shard_rx.lock().unwrap().recv() };
                    let Ok(shard) = shard else { return };
                    run_shard(source.as_ref(), &*target, &shard, &cancel, &res_tx);
                }
            });
        }
        for s in phase {
            let _ = shard_tx.send(s);
        }
        drop(shard_tx);
        drop(res_tx);

        // Draining `res_rx` until every worker hangs up doubles as the phase
        // barrier: the next phase starts only after all shards reported.
        let mut done_in_phase = 0usize;
        #[allow(clippy::explicit_counter_loop)] // counter starts at 1, not 0
        for res in res_rx {
            done_in_phase += 1;
            let is_error = res.error.is_some();
            if is_error {
                total_errors += 1;
            } else {
                total_done += 1;
            }
            let _ = tx.send(TransMoveUpdate::InstanceDone {
                number: res.number,
                modality: res.modality,
                done_in_series: done_in_phase,
                total_in_series: phase_total,
                is_error,
                message: res.error.unwrap_or_default(),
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

        let target = SendRsTarget::for_study(study);
        let is_single_instance = matches!(target, SendRsTarget::Instance { .. });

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

        let post_result =
            capable.post_send_request(target.scope(), &tx_uid, &destination_url, &target.filter());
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

            let poll_result = capable.get_send_result(target.scope(), &tx_uid);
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

/// What one SEND-RS transaction covers.
///
/// The target resource of a send request names a *collection* — `…/studies`,
/// `…/studies/{s}/series`, `…/studies/{s}/series/{r}/instances` — and the
/// origin server sends every match of the request's QIDO-style filter within
/// it. Unfiltered, `/studies/send-requests/{tx}` is the whole archive, so
/// every target carries the UID filter that narrows it to the selection.
///
/// Built on how `TransMoveSpec` is filled (`app/trans_move.rs`): a selected
/// study or series lists everything loaded under it, so the only proper subset
/// a spec can express is a single instance. A study with one series is sent
/// as that series, and a series with one instance as that instance — the same
/// objects either way.
#[derive(Debug, Clone, PartialEq)]
enum SendRsTarget {
    Study {
        study_uid: String,
    },
    Series {
        study_uid: String,
        series_uid: String,
    },
    Instance {
        study_uid: String,
        series_uid: String,
        sop_uid: String,
    },
}

impl SendRsTarget {
    fn for_study(study: &TransMoveStudy) -> Self {
        let study_uid = study.study_uid.clone();
        let [series] = study.series.as_slice() else {
            return SendRsTarget::Study { study_uid };
        };
        let series_uid = series.series_uid.clone();
        match series.instances.as_slice() {
            [instance] => SendRsTarget::Instance {
                study_uid,
                series_uid,
                sop_uid: instance.sop_uid.clone(),
            },
            _ => SendRsTarget::Series {
                study_uid,
                series_uid,
            },
        }
    }

    fn scope(&self) -> SendRsScope<'_> {
        match self {
            SendRsTarget::Study { .. } => SendRsScope::Studies,
            SendRsTarget::Series { study_uid, .. } => SendRsScope::Series { study_uid },
            SendRsTarget::Instance {
                study_uid,
                series_uid,
                ..
            } => SendRsScope::Instances {
                study_uid,
                series_uid,
            },
        }
    }

    /// The matching key that narrows [`Self::scope`]'s collection to exactly
    /// this target.
    fn filter(&self) -> Vec<(String, String)> {
        let (key, uid) = match self {
            SendRsTarget::Study { study_uid } => ("StudyInstanceUID", study_uid),
            SendRsTarget::Series { series_uid, .. } => ("SeriesInstanceUID", series_uid),
            SendRsTarget::Instance { sop_uid, .. } => ("SOPInstanceUID", sop_uid),
        };
        vec![(key.to_owned(), uid.clone())]
    }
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
        modality: s.modality,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::dimse::DimseBackend;
    use crate::backend::trans_move::{LocalTransMoveInstance, LocalTransMoveSeries};
    use crate::config::DimseConfig;
    use dicom_core::{DataElement, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};
    use std::path::PathBuf;

    const EXPLICIT_VR_LE: &str = "1.2.840.10008.1.2.1";

    fn write_object(dir: &std::path::Path, sop_class: &str, n: usize) -> PathBuf {
        static UID_COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let unique = UID_COUNTER.fetch_add(1, Ordering::Relaxed);
        let sop_uid = format!("1.2.826.0.1.3680043.9.8888.{unique}.{n}");
        let root = InMemDicomObject::from_element_iter(vec![
            DataElement::new(dicom_dictionary_std::tags::SOP_CLASS_UID, VR::UI, sop_class),
            DataElement::new(
                dicom_dictionary_std::tags::SOP_INSTANCE_UID,
                VR::UI,
                sop_uid.as_str(),
            ),
            DataElement::new(
                dicom_dictionary_std::tags::PATIENT_ID,
                VR::LO,
                "ENGINE-TEST",
            ),
            DataElement::new(
                dicom_dictionary_std::tags::INSTANCE_NUMBER,
                VR::IS,
                n.to_string(),
            ),
        ]);
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(sop_class)
            .media_storage_sop_instance_uid(sop_uid.as_str())
            .transfer_syntax(EXPLICIT_VR_LE)
            .build()
            .unwrap();
        let path = dir.join(format!("{sop_uid}.dcm"));
        root.with_exact_meta(meta).write_to_file(&path).unwrap();
        path
    }

    /// End-to-end test of the whole shard engine (local files → phases → pool
    /// → DIMSE target) against dcmtk's `storescp` (must be on PATH):
    /// `cargo test direct_send_engine_orders_rt_objects -- --ignored`
    #[test]
    #[ignore = "requires dcmtk storescp on PATH"]
    fn direct_send_engine_orders_rt_objects() {
        const CT: &str = "1.2.840.10008.5.1.4.1.1.2";
        const RTSTRUCT: &str = "1.2.840.10008.5.1.4.1.1.481.3";
        const RTPLAN: &str = "1.2.840.10008.5.1.4.1.1.481.5";
        const RTDOSE: &str = "1.2.840.10008.5.1.4.1.1.481.2";

        let base = std::env::temp_dir().join(format!("shard-engine-test-{}", std::process::id()));
        let src_dir = base.join("src");
        let out_dir = base.join("out");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();

        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let mut scp = std::process::Command::new("storescp")
            .arg("--output-directory")
            .arg(&out_dir)
            .arg(port.to_string())
            .spawn()
            .expect("spawn storescp");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "storescp did not start"
            );
            std::thread::sleep(Duration::from_millis(50));
        }

        let series = |label: &str, sop_class: &str, count: usize| LocalTransMoveSeries {
            series_label: label.to_owned(),
            modality: label.to_owned(),
            instances: (1..=count)
                .map(|n| LocalTransMoveInstance {
                    path: write_object(&src_dir, sop_class, n),
                    instance_number: n.to_string(),
                })
                .collect(),
        };
        // RT objects listed first on purpose: the engine must still send them
        // after the images.
        let source = TransMoveSource::LocalFiles(vec![
            series("RTDose", RTDOSE, 1),
            series("RTPlan", RTPLAN, 1),
            series("RTStruct", RTSTRUCT, 1),
            series("CT", CT, 4),
        ]);
        let target: Arc<dyn DicomBackend> = Arc::new(DimseBackend::new(DimseConfig::new(format!(
            "STORESCP@127.0.0.1:{port}"
        ))));

        let (tx, rx) = mpsc::channel::<TransMoveUpdate>();
        run_direct_send(
            source,
            target,
            TransMoveSpec {
                studies: Vec::new(),
                source_label: String::new(),
            },
            Arc::new(AtomicBool::new(false)),
            tx,
            egui::Context::default(),
        );

        let mut phase_labels: Vec<String> = Vec::new();
        let mut done = 0usize;
        let mut errors = 0usize;
        let mut totals = (0usize, 0usize);
        while let Ok(update) = rx.try_recv() {
            match update {
                TransMoveUpdate::SeriesStart { label, .. } => phase_labels.push(label),
                TransMoveUpdate::InstanceDone {
                    is_error, message, ..
                } => {
                    if is_error {
                        errors += 1;
                        eprintln!("instance error: {message}");
                    } else {
                        done += 1;
                    }
                }
                TransMoveUpdate::Done {
                    total_done,
                    total_errors,
                } => totals = (total_done, total_errors),
                _ => {}
            }
        }

        let stored: Vec<_> = std::fs::read_dir(&out_dir).unwrap().collect();
        scp.kill().ok();
        scp.wait().ok();
        std::fs::remove_dir_all(&base).ok();

        assert_eq!(errors, 0);
        assert_eq!(done, 7);
        assert_eq!(totals, (7, 0));
        assert_eq!(stored.len(), 7, "expected 7 files stored by storescp");
        // One phase per rank, in RT dependency order regardless of input order.
        assert_eq!(phase_labels, vec!["CT", "RTStruct", "RTPlan", "RTDose"]);
    }

    fn spec_study(series: &[&[&str]]) -> TransMoveStudy {
        TransMoveStudy {
            study_uid: "1.2.3".to_owned(),
            series: series
                .iter()
                .enumerate()
                .map(|(n, sops)| TransMoveSeries {
                    series_uid: format!("1.2.3.{n}"),
                    series_label: String::new(),
                    modality: String::new(),
                    instances: sops
                        .iter()
                        .map(|sop| TransMoveInstance {
                            sop_uid: (*sop).to_owned(),
                            sop_class_uid: String::new(),
                            instance_number: String::new(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    fn filter_of(study: &TransMoveStudy) -> Vec<(String, String)> {
        SendRsTarget::for_study(study).filter()
    }

    /// A study whose series were never loaded is still narrowed to that study —
    /// the unfiltered `/studies` collection is the whole archive.
    #[test]
    fn send_rs_study_without_loaded_series_is_filtered_by_study() {
        let study = spec_study(&[]);
        let target = SendRsTarget::for_study(&study);
        assert!(matches!(target.scope(), SendRsScope::Studies));
        assert_eq!(
            target.filter(),
            [("StudyInstanceUID".to_owned(), "1.2.3".to_owned())]
        );
    }

    #[test]
    fn send_rs_multi_series_study_is_filtered_by_study() {
        let study = spec_study(&[&["1.1"], &["2.1", "2.2"]]);
        assert!(matches!(
            SendRsTarget::for_study(&study).scope(),
            SendRsScope::Studies
        ));
        assert_eq!(
            filter_of(&study),
            [("StudyInstanceUID".to_owned(), "1.2.3".to_owned())]
        );
    }

    /// One series — loaded or not — is that series of that study, not every
    /// series in the study.
    #[test]
    fn send_rs_single_series_is_filtered_by_series() {
        for sops in [&[][..], &["1.1", "1.2", "1.3"][..]] {
            let study = spec_study(&[sops]);
            let target = SendRsTarget::for_study(&study);
            assert!(
                matches!(target.scope(), SendRsScope::Series { study_uid: "1.2.3" }),
                "{target:?}"
            );
            assert_eq!(
                target.filter(),
                [("SeriesInstanceUID".to_owned(), "1.2.3.0".to_owned())]
            );
        }
    }

    #[test]
    fn send_rs_single_instance_is_filtered_by_sop_instance() {
        let study = spec_study(&[&["1.1"]]);
        let target = SendRsTarget::for_study(&study);
        assert!(matches!(
            target.scope(),
            SendRsScope::Instances {
                study_uid: "1.2.3",
                series_uid: "1.2.3.0"
            }
        ));
        assert_eq!(
            target.filter(),
            [("SOPInstanceUID".to_owned(), "1.1".to_owned())]
        );
    }
}
