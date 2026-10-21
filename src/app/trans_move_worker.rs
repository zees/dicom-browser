//! Trans-Move background worker — performs the transfer described by a
//! [`TransMoveSpec`], reporting progress over a channel to the dialog.
//!
//! Invoked from `app::trans_move` (never from the dialog), so it lives in `app`
//! and may use `egui::Context` for repaint requests. The data types it operates
//! on are shared with the dialog and live in `backend::trans_move`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Sender},
};
use std::time::Duration;

use dicom_object::{DefaultDicomObject, open_file as dicom_open_file};

use crate::backend::trans_move::{
    InstanceRef, SeriesInstances, Shard, ShardInstance, StudySeries, TransMoveInstance,
    TransMoveSeries, TransMoveSource, TransMoveSpec, TransMoveStudy, TransMoveTransport,
    TransMoveUpdate, chunk_into_shards, phase_label,
};
use crate::backend::{
    BackendError, CMovePushScope, DicomBackend, Instance, SendRsResult, SendRsScope, SendRsStatus,
    Series, StoreItem, StoreOutcome, StoreShardError, is_retryable_transfer_error,
    new_transaction_uid,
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
                let series_list: Vec<TransMoveSeries> = match &study.series {
                    StudySeries::All { known } if known.is_empty() => {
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
                    }
                    series => series.listed().to_vec(),
                };

                for series in &series_list {
                    if cancel.load(Ordering::Relaxed) {
                        break 'studies;
                    }
                    let instances: Vec<TransMoveInstance> = match &series.instances {
                        SeriesInstances::All { known } if known.is_empty() => {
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
                        }
                        instances => instances.listed().to_vec(),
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

/// The C-MOVE-RQs that push one series: a whole series is one SERIES-level
/// move, a partial one is one IMAGE-level move per chosen instance. A partial
/// series is never moved at SERIES level — unlike a retrieval, which can drop
/// what it did not ask for, a push delivers everything it moves to the
/// external destination (plan-67 D4).
fn cmove_push_scopes(study_uid: &str, series: &TransMoveSeries) -> Vec<CMovePushScope> {
    let scope = |sop_uid: Option<String>| CMovePushScope {
        study_uid: study_uid.to_owned(),
        series_uid: Some(series.series_uid.clone()),
        sop_uid,
    };
    match &series.instances {
        SeriesInstances::All { .. } => vec![scope(None)],
        SeriesInstances::Only(list) => list
            .iter()
            .map(|i| scope(Some(i.sop_uid.clone())))
            .collect(),
    }
}

/// A sub-operation count for [`TransMoveUpdate::ServerPushProgress`],
/// saturated into its `u16`.
fn sat_u16(n: u32) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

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
    // Set once the archive is known not to serve IMAGE-level C-MOVE; partial
    // series are then reported as not sent instead of being widened.
    let mut image_level_refused = !capable.supports_instance_push();
    let log = |message: String, is_error: bool| {
        let _ = tx.send(TransMoveUpdate::Log { message, is_error });
        ctx.request_repaint();
    };

    'studies: for study in &spec.studies {
        if cancel.load(Ordering::Relaxed) {
            break 'studies;
        }

        let series_list: Vec<TransMoveSeries> = match &study.series {
            StudySeries::All { known } if known.is_empty() => {
                match source.query_series(&study.study_uid) {
                    Ok(vec) => vec.into_iter().map(series_to_spec).collect(),
                    Err(e) => {
                        log(
                            format!(
                                "C-MOVE Push: error querying series for {}: {e}",
                                study.study_uid
                            ),
                            true,
                        );
                        total_errors += 1;
                        continue 'studies;
                    }
                }
            }
            series => series.listed().to_vec(),
        };

        for series in &series_list {
            if cancel.load(Ordering::Relaxed) {
                break 'studies;
            }

            let label = &series.series_label;
            let scopes = cmove_push_scopes(&study.study_uid, series);
            let partial = matches!(series.instances, SeriesInstances::Only(_));
            if partial && image_level_refused {
                total_errors += scopes.len();
                log(
                    format!(
                        "  ✗ {label}: {} selected instance(s) not sent — the archive does not \
                         serve instance-level C-MOVE. Select whole series, or use Direct.",
                        scopes.len()
                    ),
                    true,
                );
                continue;
            }
            if partial {
                log(
                    format!(
                        "▶ C-MOVE Push: {label} — {} selected instance(s) → {destination_aet}",
                        scopes.len()
                    ),
                    false,
                );
            } else {
                log(format!("▶ C-MOVE Push: {label} → {destination_aet}"), false);
            }

            // Counters of the moves already finished in this series, so a
            // partial series shows one running total, not a line per instance.
            let mut finished = [0u32; 3]; // completed, failed, warning
            for (k, scope) in scopes.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    break 'studies;
                }
                let moves_left = (scopes.len() - k - 1) as u32;
                let mut last = [0u32; 3];
                let mut any_suboperation = false;
                let result = capable.cmove_push(scope, &destination_aet, &mut |p| {
                    let counts = [p.completed, p.failed, p.warning].map(u32::from);
                    any_suboperation |= counts.iter().sum::<u32>() + u32::from(p.remaining) > 0;
                    last = counts;
                    let _ = tx.send(TransMoveUpdate::ServerPushProgress {
                        label: label.clone(),
                        completed: sat_u16(finished[0] + counts[0]),
                        failed: sat_u16(finished[1] + counts[1]),
                        warning: sat_u16(finished[2] + counts[2]),
                        remaining: sat_u16(u32::from(p.remaining) + moves_left),
                    });
                    ctx.request_repaint();
                });
                match result {
                    // An archive that does not serve IMAGE level may complete
                    // the move without a single sub-operation. Retrying at
                    // SERIES level is not an option for a push, so stop here.
                    Ok(()) if scope.sop_uid.is_some() && !any_suboperation => {
                        image_level_refused = true;
                        let skipped = scopes.len() - k;
                        total_errors += skipped;
                        log(
                            format!(
                                "  ✗ {label}: the archive moved nothing for an instance-level \
                                 C-MOVE and may not serve that level; {skipped} selected \
                                 instance(s) not sent. Select whole series, or use Direct."
                            ),
                            true,
                        );
                        break;
                    }
                    Ok(()) => total_done += 1,
                    Err(e) => {
                        total_errors += 1;
                        let what = match &scope.sop_uid {
                            Some(sop) => format!("{label} (instance {sop})"),
                            None => label.clone(),
                        };
                        log(format!("  ✗ C-MOVE Push error for {what}: {e}"), true);
                    }
                }
                for (sum, n) in finished.iter_mut().zip(last) {
                    *sum += n;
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

/// Most SEND-RS transactions open at once. A selection of single instances is
/// one transaction each, and posting hundreds at once would swamp the origin
/// server; this many keep it busy while the worker polls.
const SEND_RS_MAX_IN_FLIGHT: usize = 8;

/// One posted, not yet terminal SEND-RS transaction.
struct SendRsJob {
    target: SendRsTarget,
    label: String,
    tx_uid: String,
    /// Latest counters reported: completed, failed, warning, remaining.
    last: [u32; 4],
    /// Seconds the server asked us to wait before polling again.
    poll_secs: u64,
}

fn send_rs_counts(r: &SendRsResult) -> [u32; 4] {
    [r.completed, r.failed, r.warning, r.remaining].map(u32::from)
}

fn send_rs_poll_secs(r: &SendRsResult) -> u64 {
    r.retry_after.unwrap_or(5).clamp(2, 30)
}

/// One progress line per label (a series, or a study), summing its finished
/// and open transactions; transactions still queued count as remaining.
fn send_rs_progress(
    label: &str,
    finished: &HashMap<String, [u32; 4]>,
    in_flight: &[SendRsJob],
    queued: &VecDeque<PlannedSend>,
) -> TransMoveUpdate {
    let mut sum = finished.get(label).copied().unwrap_or_default();
    for job in in_flight.iter().filter(|j| j.label == label) {
        for (s, n) in sum.iter_mut().zip(job.last) {
            *s += n;
        }
    }
    sum[3] += queued.iter().filter(|p| p.label == label).count() as u32;
    TransMoveUpdate::ServerPushProgress {
        label: label.to_owned(),
        completed: sat_u16(sum[0]),
        failed: sat_u16(sum[1]),
        warning: sat_u16(sum[2]),
        remaining: sat_u16(sum[3]),
    }
}

/// Fold a terminal transaction's final counters into its label's total. Its
/// `remaining` is dropped: a terminal transaction has nothing left to do.
fn retire(job: &SendRsJob, finished: &mut HashMap<String, [u32; 4]>) {
    let sum = finished.entry(job.label.clone()).or_default();
    for (s, n) in sum.iter_mut().zip(job.last).take(3) {
        *s += n;
    }
}

/// Sleep `secs`, waking early when the transfer is cancelled.
fn sleep_unless_cancelled(secs: u64, cancel: &AtomicBool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    while !cancel.load(Ordering::Relaxed) {
        let now = std::time::Instant::now();
        if now >= deadline {
            return;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(200)));
    }
}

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
    let send = |update: TransMoveUpdate| {
        let _ = tx.send(update);
        ctx.request_repaint();
    };

    let mut queued: VecDeque<PlannedSend> =
        spec.studies.iter().flat_map(SendRsTarget::plan).collect();
    let mut targets_per_label: HashMap<String, usize> = HashMap::new();
    for p in &queued {
        *targets_per_label.entry(p.label.clone()).or_default() += 1;
    }
    let mut announced: HashSet<String> = HashSet::new();
    let mut in_flight: Vec<SendRsJob> = Vec::new();
    // Counters of terminal transactions, per label.
    let mut finished: HashMap<String, [u32; 4]> = HashMap::new();

    while !cancel.load(Ordering::Relaxed) {
        // ── Post until the window is full ─────────────────────────────────
        while in_flight.len() < SEND_RS_MAX_IN_FLIGHT
            && let Some(planned) = queued.pop_front()
        {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let label = planned.label.clone();
            if announced.insert(label.clone()) {
                let message = match (&planned.target, targets_per_label[&label]) {
                    (SendRsTarget::Instance { .. }, n) => format!(
                        "▶ SEND-RS Push: {label} — {n} selected instance(s) → {destination_url}"
                    ),
                    _ => format!("▶ SEND-RS Push: {label} → {destination_url}"),
                };
                send(TransMoveUpdate::Log {
                    message,
                    is_error: false,
                });
            }

            let tx_uid = new_transaction_uid();
            let target = planned.target;
            match capable.post_send_request(
                target.scope(),
                &tx_uid,
                &destination_url,
                &target.filter(),
            ) {
                Err(e) => {
                    total_errors += 1;
                    send(TransMoveUpdate::Log {
                        message: format!(
                            "  ✗ SEND-RS POST error for {}: {e}",
                            target.describe(&label)
                        ),
                        is_error: true,
                    });
                }
                Ok(r) => {
                    let job = SendRsJob {
                        target,
                        label: label.clone(),
                        tx_uid,
                        last: send_rs_counts(&r),
                        poll_secs: send_rs_poll_secs(&r),
                    };
                    if matches!(r.status, SendRsStatus::Pending) {
                        in_flight.push(job);
                    } else {
                        if matches!(r.status, SendRsStatus::Success | SendRsStatus::Warning) {
                            total_done += 1;
                        } else {
                            total_errors += 1;
                        }
                        retire(&job, &mut finished);
                    }
                    send(send_rs_progress(&label, &finished, &in_flight, &queued));
                }
            }
        }

        // The window only stays empty once nothing is left to post.
        if in_flight.is_empty() {
            break;
        }

        let wait = in_flight.iter().map(|j| j.poll_secs).min().unwrap_or(5);
        sleep_unless_cancelled(wait, &cancel);
        if cancel.load(Ordering::Relaxed) {
            break;
        }

        // ── Poll every open transaction once ──────────────────────────────
        let mut i = 0;
        while i < in_flight.len() {
            let job = &mut in_flight[i];
            let label = job.label.clone();
            let terminal = match capable.get_send_result(job.target.scope(), &job.tx_uid) {
                Err(e) => {
                    total_errors += 1;
                    send(TransMoveUpdate::Log {
                        message: format!(
                            "  ✗ SEND-RS poll error for {}: {e}",
                            job.target.describe(&label)
                        ),
                        is_error: true,
                    });
                    true
                }
                Ok(r) => {
                    job.last = send_rs_counts(&r);
                    job.poll_secs = send_rs_poll_secs(&r);
                    match r.status {
                        SendRsStatus::Pending => false,
                        SendRsStatus::Success | SendRsStatus::Warning => {
                            total_done += 1;
                            true
                        }
                        SendRsStatus::Failure => {
                            total_errors += 1;
                            true
                        }
                    }
                }
            };
            if terminal {
                let job = in_flight.remove(i);
                retire(&job, &mut finished);
            } else {
                i += 1;
            }
            send(send_rs_progress(&label, &finished, &in_flight, &queued));
        }
    }

    send(TransMoveUpdate::Done {
        total_done,
        total_errors,
    });
}

/// What one SEND-RS transaction covers.
///
/// The target resource of a send request names a *collection* — `…/studies`,
/// `…/studies/{s}/series`, `…/studies/{s}/series/{r}/instances` — and the
/// origin server sends every match of the request's QIDO-style filter within
/// it. Unfiltered, `/studies/send-requests/{tx}` is the whole archive, so
/// every target carries the UID filter that narrows it to the selection.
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

/// A target together with the progress label it reports under: its series,
/// or `Study <uid>` for a whole study.
#[derive(Debug)]
struct PlannedSend {
    target: SendRsTarget,
    label: String,
}

impl SendRsTarget {
    /// The transactions that send exactly what `study` selects: a whole study
    /// is one, a whole series is one, and each chosen instance of a partial
    /// series is one (plan-67 §3.4) — never a wider collection than selected.
    fn plan(study: &TransMoveStudy) -> Vec<PlannedSend> {
        let study_uid = &study.study_uid;
        let series = match &study.series {
            StudySeries::All { .. } => {
                return vec![PlannedSend {
                    target: SendRsTarget::Study {
                        study_uid: study_uid.clone(),
                    },
                    label: format!("Study {study_uid}"),
                }];
            }
            StudySeries::Only(series) => series,
        };
        let mut planned = Vec::new();
        for s in series {
            let planned_send = |target| PlannedSend {
                target,
                label: s.series_label.clone(),
            };
            match &s.instances {
                SeriesInstances::All { .. } => planned.push(planned_send(SendRsTarget::Series {
                    study_uid: study_uid.clone(),
                    series_uid: s.series_uid.clone(),
                })),
                SeriesInstances::Only(list) => planned.extend(list.iter().map(|i| {
                    planned_send(SendRsTarget::Instance {
                        study_uid: study_uid.clone(),
                        series_uid: s.series_uid.clone(),
                        sop_uid: i.sop_uid.clone(),
                    })
                })),
            }
        }
        planned
    }

    /// `label`, naming the instance for an instance target — for error lines.
    fn describe(&self, label: &str) -> String {
        match self {
            SendRsTarget::Instance { sop_uid, .. } => format!("{label} (instance {sop_uid})"),
            _ => label.to_owned(),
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
        instances: SeriesInstances::All { known: Vec::new() },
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

    fn spec_instance(sop: &str) -> TransMoveInstance {
        TransMoveInstance {
            sop_uid: sop.to_owned(),
            sop_class_uid: String::new(),
            instance_number: String::new(),
        }
    }

    /// Series `1.2.3.{n}` labelled `S{n}`: `None` is the whole series, `Some`
    /// exactly the listed SOP Instance UIDs.
    fn spec_series(n: usize, sops: Option<&[&str]>) -> TransMoveSeries {
        TransMoveSeries {
            series_uid: format!("1.2.3.{n}"),
            series_label: format!("S{n}"),
            modality: String::new(),
            instances: match sops {
                None => SeriesInstances::All { known: Vec::new() },
                Some(sops) => {
                    SeriesInstances::Only(sops.iter().map(|s| spec_instance(s)).collect())
                }
            },
        }
    }

    fn whole_study() -> TransMoveStudy {
        TransMoveStudy {
            study_uid: "1.2.3".to_owned(),
            series: StudySeries::All {
                known: vec![spec_series(0, None), spec_series(1, None)],
            },
        }
    }

    fn study_of(series: Vec<TransMoveSeries>) -> TransMoveStudy {
        TransMoveStudy {
            study_uid: "1.2.3".to_owned(),
            series: StudySeries::Only(series),
        }
    }

    fn targets(study: &TransMoveStudy) -> Vec<SendRsTarget> {
        SendRsTarget::plan(study)
            .into_iter()
            .map(|p| p.target)
            .collect()
    }

    /// A whole study is one transaction narrowed to that study — the
    /// unfiltered `/studies` collection is the whole archive — whether or not
    /// its series were loaded.
    #[test]
    fn send_rs_whole_study_is_one_study_target() {
        let empty = TransMoveStudy {
            study_uid: "1.2.3".to_owned(),
            series: StudySeries::All { known: Vec::new() },
        };
        for study in [empty, whole_study()] {
            let planned = SendRsTarget::plan(&study);
            assert_eq!(planned.len(), 1);
            assert!(matches!(planned[0].target.scope(), SendRsScope::Studies));
            assert_eq!(
                planned[0].target.filter(),
                [("StudyInstanceUID".to_owned(), "1.2.3".to_owned())]
            );
        }
    }

    /// A whole series is that series of that study, not every series in it.
    #[test]
    fn send_rs_whole_series_is_one_series_target() {
        let study = study_of(vec![spec_series(0, None)]);
        let planned = SendRsTarget::plan(&study);
        assert_eq!(planned.len(), 1);
        let target = &planned[0].target;
        assert!(
            matches!(target.scope(), SendRsScope::Series { study_uid: "1.2.3" }),
            "{target:?}"
        );
        assert_eq!(
            target.filter(),
            [("SeriesInstanceUID".to_owned(), "1.2.3.0".to_owned())]
        );
        assert_eq!(planned[0].label, "S0");
    }

    #[test]
    fn send_rs_single_instance_is_filtered_by_sop_instance() {
        let study = study_of(vec![spec_series(0, Some(&["1.1"]))]);
        let planned = SendRsTarget::plan(&study);
        assert_eq!(planned.len(), 1);
        assert!(matches!(
            planned[0].target.scope(),
            SendRsScope::Instances {
                study_uid: "1.2.3",
                series_uid: "1.2.3.0"
            }
        ));
        assert_eq!(
            planned[0].target.filter(),
            [("SOPInstanceUID".to_owned(), "1.1".to_owned())]
        );
    }

    /// Several instances of one series used to widen to the whole series:
    /// each must be its own transaction, reporting under the series label.
    #[test]
    fn send_rs_instance_subset_is_never_widened_to_the_series() {
        let study = study_of(vec![spec_series(0, Some(&["1.1", "1.2", "1.3"]))]);
        let planned = SendRsTarget::plan(&study);
        assert_eq!(planned.len(), 3);
        assert!(planned.iter().all(|p| p.label == "S0"));
        let sops: Vec<_> = planned
            .iter()
            .map(|p| match &p.target {
                SendRsTarget::Instance { sop_uid, .. } => sop_uid.as_str(),
                other => panic!("widened to {other:?}"),
            })
            .collect();
        assert_eq!(sops, ["1.1", "1.2", "1.3"]);
    }

    /// Two of a study's series used to widen to the whole study.
    #[test]
    fn send_rs_series_subset_is_never_widened_to_the_study() {
        let study = study_of(vec![spec_series(0, None), spec_series(1, Some(&["2.1"]))]);
        assert_eq!(
            targets(&study),
            [
                SendRsTarget::Series {
                    study_uid: "1.2.3".to_owned(),
                    series_uid: "1.2.3.0".to_owned(),
                },
                SendRsTarget::Instance {
                    study_uid: "1.2.3".to_owned(),
                    series_uid: "1.2.3.1".to_owned(),
                    sop_uid: "2.1".to_owned(),
                },
            ]
        );
    }

    /// An empty selection means nothing, never "everything".
    #[test]
    fn empty_selections_send_nothing() {
        assert!(targets(&study_of(Vec::new())).is_empty());
        assert!(targets(&study_of(vec![spec_series(0, Some(&[]))])).is_empty());
        assert!(cmove_push_scopes("1.2.3", &spec_series(0, Some(&[]))).is_empty());
    }

    #[test]
    fn cmove_push_moves_a_whole_series_at_series_level() {
        assert_eq!(
            cmove_push_scopes("1.2.3", &spec_series(0, None)),
            [CMovePushScope {
                study_uid: "1.2.3".to_owned(),
                series_uid: Some("1.2.3.0".to_owned()),
                sop_uid: None,
            }]
        );
    }

    /// A partial series is one IMAGE-level move per chosen instance — before
    /// plan-67 it was one SERIES-level move, sending the whole series.
    #[test]
    fn cmove_push_moves_a_partial_series_instance_by_instance() {
        let scopes = cmove_push_scopes("1.2.3", &spec_series(0, Some(&["1.1", "1.2"])));
        assert_eq!(
            scopes,
            ["1.1", "1.2"].map(|sop| CMovePushScope {
                study_uid: "1.2.3".to_owned(),
                series_uid: Some("1.2.3.0".to_owned()),
                sop_uid: Some(sop.to_owned()),
            })
        );
    }

    fn job(label: &str, last: [u32; 4]) -> SendRsJob {
        SendRsJob {
            target: SendRsTarget::Study {
                study_uid: "1.2.3".to_owned(),
            },
            label: label.to_owned(),
            tx_uid: String::new(),
            last,
            poll_secs: 5,
        }
    }

    /// One progress line per label: finished plus open transactions, and
    /// each still-queued transaction counted as remaining.
    #[test]
    fn send_rs_progress_sums_a_label_across_transactions() {
        let mut finished = HashMap::new();
        retire(&job("S0", [1, 0, 0, 7]), &mut finished);
        retire(&job("S1", [9, 9, 9, 9]), &mut finished);
        let in_flight = [job("S0", [0, 1, 0, 1]), job("S1", [5, 0, 0, 0])];
        let queued: VecDeque<PlannedSend> = SendRsTarget::plan(&study_of(vec![
            spec_series(0, Some(&["a", "b"])),
            spec_series(1, Some(&["c"])),
        ]))
        .into();

        let TransMoveUpdate::ServerPushProgress {
            label,
            completed,
            failed,
            warning,
            remaining,
        } = send_rs_progress("S0", &finished, &in_flight, &queued)
        else {
            panic!("not a progress update");
        };
        assert_eq!(label, "S0");
        // A retired transaction's last `remaining` (7) no longer counts.
        assert_eq!((completed, failed, warning, remaining), (1, 1, 0, 1 + 2));
    }
}
