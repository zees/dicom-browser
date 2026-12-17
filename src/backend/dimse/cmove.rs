//! C-MOVE SCU and SCP (shared persistent listener) implementation.
//!
//! Retrieval level is chosen by need, not by one global switch:
//! - a whole series (viewer, SEG/REG loads, ZIP export) is one SERIES-level
//!   C-MOVE — the archive streams it, possibly over several parallel C-STORE
//!   associations;
//! - a single object (RT Plan, RT Dose, …) is one IMAGE-level C-MOVE, never
//!   its whole series;
//! - a batch is planned per series ([`DimseBackend::do_cmove_batch`]): a series
//!   the batch asks for completely is moved at SERIES level, a partial one
//!   instance by instance.
//!
//! An archive that answers IMAGE-level C-MOVE with nothing is retried at
//! SERIES level, and once that works the connection stops trying IMAGE level.

use super::BackendError;
use super::DimseBackend;
use super::assoc::{
    base_assoc_opts, establish_dimse_assoc, is_dimse_tls_enabled, with_read_timeout,
};
use super::attr::{find_pc_ts, get_str, get_u16};
use super::pdu::{
    CF_C_STORE_RQ, IMPLICIT_VR_LE, NO_DATASET, STORAGE_CLASSES, STUDY_ROOT_MOVE, build_cmove_rq,
    build_cstore_rsp, encode_dataset, parse_as_dcm_object, parse_command_field_status,
    split_command_data, status_detail,
};
use super::pdu::{decode_implicit_le, error_chain};
use crate::backend::{
    CMovePushCapable, CMovePushProgress, CMovePushScope, DicomBackend, InstanceRef, RetrieveOutcome,
};
use crate::config::{DimseConfig, RetrieveMode};
use dicom_core::{DataElement, VR};
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use dicom_ul::association::CloseSocket;
use dicom_ul::association::server::{ServerAssociation, ServerAssociationOptions};
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use log::{debug, error, info, warn};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;

use crate::dicomhelper::raw_bytes::part10_with_meta;

/// What reaches a waiting `do_cmove` call while its C-MOVE runs.
// Nearly every event is an `Instance`; boxing it would only add an allocation.
#[allow(clippy::large_enum_variant)]
pub(super) enum MoveEvent {
    /// One C-STORE sub-operation's dataset — with its bytes when the caller
    /// asked to keep them — or why it could not be parsed.
    Instance(Result<(DefaultDicomObject, Option<Bytes>), String>),
    /// Number of sub-operations, from the first Pending C-MOVE-RSP stating it.
    Total(usize),
}

/// Shared state for the persistent C-MOVE SCP listener.
/// Maps `MoveOriginatorMessageID → event sender` so each concurrent
/// `do_cmove` call receives only its own C-STORE sub-operations — however
/// many associations the archive spreads them over.
pub(super) struct SharedCmoveScp {
    pub(super) channels: Mutex<HashMap<u16, MoveSink>>,
}

/// Where one `do_cmove` call's sub-operations go.
#[derive(Clone)]
pub(super) struct MoveSink {
    tx: Sender<MoveEvent>,
    /// Keep each arrival's bytes as a Part-10 file (plan-74): only the
    /// single-instance view retrieval asks, so series moves never double
    /// their memory.
    keep_bytes: bool,
}

/// Registration of one `do_cmove` call with the shared SCP. Dropping it removes
/// the channel, which is what lets the caller's drain loop end — so it is
/// dropped on every exit path of the SCU exchange, panics included.
struct MoveRegistration<'a> {
    scp: &'a SharedCmoveScp,
    msg_id: u16,
}

impl Drop for MoveRegistration<'_> {
    fn drop(&mut self) {
        self.scp
            .channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.msg_id);
    }
}

/// How a C-MOVE's response exchange ended, when it got that far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MoveEnd {
    /// Final C-MOVE-RSP.
    Status {
        status: u16,
        /// The status with its meaning and what the archive said about it
        /// (Error Comment, Offending Element) — see [`status_detail`] — plus,
        /// when delivery evidently failed, a hint at the cause.
        detail: String,
        /// Number of Failed Sub-operations (0 when the archive leaves it out).
        failed_subops: u16,
    },
    /// The archive released or aborted before sending a final response.
    Cut,
}

/// Success (0x0000) and Warning (0xBxxx — some sub-operations failed) are not
/// failures of the move itself; everything else is.
fn is_failure_status(s: u16) -> bool {
    s != 0x0000 && s & 0xF000 != 0xB000
}

impl MoveEnd {
    fn is_failure(&self) -> bool {
        match self {
            MoveEnd::Status { status, .. } => is_failure_status(*status),
            MoveEnd::Cut => true,
        }
    }

    fn describe(&self) -> String {
        match self {
            MoveEnd::Status { detail, .. } => detail.clone(),
            MoveEnd::Cut => "association ended before the final response".to_owned(),
        }
    }

    /// Explain a move that delivered nothing to the listener (AE `aet`, port
    /// `port`) when the archive says why: it does not know the destination
    /// (0xA801), or its C-STORE sub-operations failed — almost always the
    /// archive being unable to connect back (its entry for `aet` names the
    /// wrong address, or a firewall / Windows "Public" network profile blocks
    /// the port). C-FIND working proves nothing here: it only connects out.
    fn add_delivery_hint(&mut self, aet: &str, port: u16) {
        let MoveEnd::Status {
            status,
            detail,
            failed_subops,
        } = self
        else {
            return;
        };
        if *status == 0xA801 {
            detail.push_str(&format!(
                " — the archive does not know the move destination \"{aet}\": register \
                 this AE title there with this computer's address and port {port}"
            ));
        } else if *failed_subops > 0 {
            detail.push_str(&format!(
                " — nothing reached this computer's C-MOVE listener (AE \"{aet}\", port \
                 {port}): the archive could probably not connect back. Check that its entry \
                 for \"{aet}\" names this computer's address and port {port}, and that the \
                 firewall allows incoming TCP on port {port} for the active network profile \
                 (VPN adapters are often \"Public\")"
            ));
        }
    }
}

/// One unit of work in a planned C-MOVE batch.
#[derive(Debug, PartialEq, Eq)]
enum MoveUnit {
    /// One SERIES-level C-MOVE answering all these batch indices.
    Series(Vec<usize>),
    /// One IMAGE-level C-MOVE for this batch index.
    Instance(usize),
}

/// Decide per series how a batch is moved. A series is moved at SERIES level
/// when the batch asks for all of it — the distinct SOP Instance UIDs requested
/// reach the archive's NumberOfSeriesRelatedInstances (`series_count`) — or
/// when the archive has proved not to serve IMAGE level. Everything else is
/// moved instance by instance, so a single RT Dose or three images of a
/// 500-image series never pull the whole series. An unknown count means
/// instance by instance: slower, but never over-fetching.
///
/// Without `series_mode` (`ParallelInstanceGet`) every instance is its own
/// IMAGE-level move, unless IMAGE level is known not to work. A series with one
/// requested instance skips the count query: SERIES or IMAGE level, it is one
/// move. Units keep the batch's first-seen series order.
fn plan_move_units(
    items: &[InstanceRef],
    series_mode: bool,
    image_level_unsupported: bool,
    mut series_count: impl FnMut(&str, &str) -> Option<usize>,
) -> Vec<MoveUnit> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut group_of: HashMap<(&str, &str), usize> = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        let key = (item.study_uid.as_str(), item.series_uid.as_str());
        let group = *group_of.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[group].push(index);
    }

    let mut units = Vec::new();
    for group in groups {
        let mut covers_series = || {
            let first = &items[group[0]];
            let requested: HashSet<&str> =
                group.iter().map(|&i| items[i].sop_uid.as_str()).collect();
            series_count(&first.study_uid, &first.series_uid)
                .is_some_and(|count| requested.len() >= count)
        };
        let whole_series =
            group.len() > 1 && (image_level_unsupported || (series_mode && covers_series()));
        if whole_series {
            units.push(MoveUnit::Series(group));
        } else {
            units.extend(group.into_iter().map(MoveUnit::Instance));
        }
    }
    units
}

/// SOP Instance UID of an object received over C-MOVE. The file meta is built
/// from the C-STORE-RQ's Affected SOP Instance UID, so it is always present.
fn received_sop_uid(obj: &DefaultDicomObject) -> &str {
    obj.meta()
        .media_storage_sop_instance_uid()
        .trim_end_matches(['\0', ' '])
}

impl DimseBackend {
    /// C-MOVE one instance. IMAGE level first; if the archive completes that
    /// move without delivering anything, retry once at SERIES level and keep
    /// only the wanted instance. When the retry is what worked, the archive
    /// evidently does not serve IMAGE-level C-MOVE, and the connection goes
    /// straight to SERIES level from then on.
    pub(super) fn do_cmove_instance(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        self.do_cmove_instance_with(study_uid, series_uid, sop_uid, false)
            .map(|(obj, _)| obj)
    }

    /// [`do_cmove_instance`](Self::do_cmove_instance), keeping the received
    /// data set behind a locally built file meta group when `keep_bytes`.
    pub(super) fn do_cmove_instance_with(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
        keep_bytes: bool,
    ) -> Result<(DefaultDicomObject, Option<Bytes>), BackendError> {
        let image_level_tried = !self.skips_image_level_move();
        if image_level_tried {
            let mut result: Option<(DefaultDicomObject, Option<Bytes>)> = None;
            let end = self.do_cmove(
                study_uid,
                series_uid,
                Some(sop_uid),
                keep_bytes,
                &mut |_| {},
                &mut |obj, raw| {
                    result.get_or_insert((obj, raw));
                },
            )?;
            if let Some(obj) = result {
                return Ok(obj);
            }
            warn!(
                "C-MOVE: IMAGE-level move of {sop_uid} delivered nothing ({}); \
                 retrying at SERIES level",
                end.describe()
            );
        }

        let mut result: Option<(DefaultDicomObject, Option<Bytes>)> = None;
        let end = self.do_cmove(
            study_uid,
            series_uid,
            None,
            keep_bytes,
            &mut |_| {},
            &mut |obj, raw| {
                if result.is_none() && received_sop_uid(&obj) == sop_uid {
                    result = Some((obj, raw));
                }
            },
        )?;
        match result {
            Some(obj) => {
                if image_level_tried
                    && !self
                        .image_level_move_unsupported
                        .swap(true, Ordering::Relaxed)
                {
                    info!(
                        "C-MOVE: the archive answers IMAGE-level C-MOVE only through \
                         SERIES level; using SERIES level for this connection"
                    );
                }
                Ok(obj)
            }
            None if end.is_failure() => Err(BackendError(format!(
                "C-MOVE of {sop_uid} failed: {}",
                end.describe()
            ))),
            None => Err(BackendError(format!(
                "C-MOVE: instance {sop_uid} not received ({})",
                end.describe()
            ))),
        }
    }

    /// Whether this connection has learned that the archive does not serve
    /// IMAGE-level C-MOVE (see [`do_cmove_instance`](Self::do_cmove_instance)).
    pub(super) fn skips_image_level_move(&self) -> bool {
        self.image_level_move_unsupported.load(Ordering::Relaxed)
    }

    /// C-MOVE a whole series at SERIES level, streaming each instance to
    /// `on_instance` as it arrives. `on_total` gets the sub-operation count
    /// once the archive states it in a Pending response.
    pub(super) fn do_cmove_series(
        &self,
        study_uid: &str,
        series_uid: &str,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let t_total = std::time::Instant::now();
        let mut received = 0usize;
        let end = self.do_cmove(
            study_uid,
            series_uid,
            None,
            false,
            on_total,
            &mut |obj, _| {
                received += 1;
                on_instance(obj);
            },
        )?;
        info!(
            "C-MOVE SERIES {series_uid} DONE: {received} instances, {}, total={:.0}ms",
            end.describe(),
            t_total.elapsed().as_secs_f64() * 1000.0,
        );
        if end.is_failure() {
            return Err(BackendError(format!(
                "C-MOVE of series {series_uid} failed: {}",
                end.describe()
            )));
        }
        Ok(())
    }

    /// Retrieve a batch by C-MOVE, planned per series (see
    /// [`plan_cmove_units`](Self::plan_cmove_units)). Units run on a pool of
    /// `retrieve_parallelism()` workers; results reach `on_instance` on the
    /// calling thread, in completion order, one per item.
    pub(super) fn do_cmove_batch(
        &self,
        items: &[InstanceRef],
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        if items.is_empty() {
            return Ok(());
        }
        let t_total = std::time::Instant::now();
        let units = self.plan_cmove_units(items);
        let series_units = units
            .iter()
            .filter(|u| matches!(u, MoveUnit::Series(_)))
            .count();
        let workers = self.retrieve_parallelism().clamp(1, units.len());
        debug!(
            "C-MOVE batch: {} instance(s) as {series_units} SERIES-level + {} IMAGE-level \
             move(s), {workers} parallel",
            items.len(),
            units.len() - series_units,
        );

        let mut received = 0usize;
        let mut failed = 0usize;
        let next = AtomicUsize::new(0);
        let (tx, rx) =
            std::sync::mpsc::channel::<(usize, Result<DefaultDicomObject, BackendError>)>();
        let trace = &crate::logging::TraceContext::current();
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let tx = tx.clone();
                let (next, units) = (&next, &units);
                scope.spawn(move || {
                    trace.in_scope(|| {
                        loop {
                            let Some(unit) = units.get(next.fetch_add(1, Ordering::Relaxed)) else {
                                return;
                            };
                            match unit {
                                MoveUnit::Instance(index) => {
                                    let item = &items[*index];
                                    let object = self.do_cmove_instance(
                                        &item.study_uid,
                                        &item.series_uid,
                                        &item.sop_uid,
                                    );
                                    if tx.send((*index, object)).is_err() {
                                        return;
                                    }
                                }
                                MoveUnit::Series(indices) => {
                                    self.cmove_series_subset(
                                        items,
                                        indices,
                                        &mut |index, object| {
                                            let _ = tx.send((index, object));
                                        },
                                    );
                                }
                            }
                        }
                    })
                });
            }
            // Close the last sender so the loop below ends once all workers finish.
            drop(tx);
            for (index, object) in rx {
                match &object {
                    Ok(_) => received += 1,
                    Err(_) => failed += 1,
                }
                on_instance(RetrieveOutcome {
                    item: &items[index],
                    index,
                    object,
                });
            }
        });

        info!(
            "C-MOVE batch DONE: {received}/{} instances ({failed} failed), {series_units} \
             SERIES-level move(s), {workers} parallel, total={:.0}ms",
            items.len(),
            t_total.elapsed().as_secs_f64() * 1000.0,
        );
        Ok(())
    }

    /// [`plan_move_units`] with this connection's mode, what it has learned
    /// about IMAGE level, and the archive's series instance counts.
    fn plan_cmove_units(&self, items: &[InstanceRef]) -> Vec<MoveUnit> {
        plan_move_units(
            items,
            matches!(self.config.retrieve_mode, RetrieveMode::SeriesGet),
            self.skips_image_level_move(),
            |study_uid, series_uid| self.series_instance_count(study_uid, series_uid),
        )
    }

    /// Move one series at SERIES level and answer the batch indices in `group`
    /// from what arrives. Instances the batch did not ask for are dropped;
    /// requested ones that never arrive are reported as failures.
    fn cmove_series_subset(
        &self,
        items: &[InstanceRef],
        group: &[usize],
        on_result: &mut dyn FnMut(usize, Result<DefaultDicomObject, BackendError>),
    ) {
        let first = &items[group[0]];
        let mut wanted: HashMap<&str, Vec<usize>> = HashMap::new();
        for &index in group {
            wanted
                .entry(items[index].sop_uid.as_str())
                .or_default()
                .push(index);
        }
        let mut extra = 0usize;
        let end = self.do_cmove(
            &first.study_uid,
            &first.series_uid,
            None,
            false,
            &mut |_| {},
            &mut |obj, _| match wanted.remove(received_sop_uid(&obj)) {
                Some(indices) => {
                    let (last, rest) = indices.split_last().expect("non-empty");
                    for &index in rest {
                        on_result(index, Ok(obj.clone()));
                    }
                    on_result(*last, Ok(obj));
                }
                None => extra += 1,
            },
        );
        if extra > 0 {
            debug!(
                "C-MOVE series {}: dropped {extra} instance(s) the batch did not ask for",
                first.series_uid
            );
        }

        let reason = match &end {
            Err(e) => e.to_string(),
            Ok(end) if end.is_failure() => format!("C-MOVE failed: {}", end.describe()),
            Ok(_) => "not delivered by the SERIES-level C-MOVE".to_owned(),
        };
        for index in wanted.into_values().flatten() {
            on_result(
                index,
                Err(BackendError(format!(
                    "C-MOVE: instance {}: {reason}",
                    items[index].sop_uid
                ))),
            );
        }
    }

    /// Core C-MOVE.
    ///
    /// Registers a per-call channel with the shared SCP, runs the SCU exchange
    /// on a scoped thread, and meanwhile hands every received object to
    /// `on_instance` on the calling thread **as it arrives** — so a caller can
    /// decode while the rest of the series is still on the wire. Nothing is
    /// written to disk.
    ///
    /// `sop_uid = Some(...)` → IMAGE-level retrieval; `None` → SERIES-level.
    /// `Err` means the exchange itself failed (association, network);
    /// `Ok(end)` tells how the archive ended the move.
    fn do_cmove(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: Option<&str>,
        keep_bytes: bool,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject, Option<Bytes>),
    ) -> Result<MoveEnd, BackendError> {
        let scp = self.cmove_scp.as_deref().ok_or_else(|| {
            BackendError("C-MOVE SCP not available (port bind failed at startup)".to_owned())
        })?;
        // Unique MessageID lets the shared SCP route incoming C-STORE sub-ops
        // back to this specific call. 0 is skipped: it is what an archive that
        // omits MoveOriginatorMessageID looks like.
        let msg_id = loop {
            let id = self.move_msg_counter.fetch_add(1, Ordering::Relaxed);
            if id != 0 {
                break id;
            }
        };
        let (tx, rx) = std::sync::mpsc::channel::<MoveEvent>();
        scp.channels.lock().unwrap().insert(
            msg_id,
            MoveSink {
                tx: tx.clone(),
                keep_bytes,
            },
        );
        let registration = MoveRegistration { scp, msg_id };

        let trace = crate::logging::TraceContext::current();
        std::thread::scope(|scope| {
            let scu = scope.spawn(move || {
                // Both dropped when the exchange ends, however it ends — which
                // closes the channel once in-flight sub-operations are in.
                let _registration = registration;
                let tx = tx;
                trace.in_scope(|| {
                    self.cmove_exchange(study_uid, series_uid, sop_uid, msg_id, &mut |total| {
                        let _ = tx.send(MoveEvent::Total(total));
                    })
                })
            });

            let mut total_reported = false;
            let mut delivered = 0usize;
            for event in rx {
                match event {
                    MoveEvent::Instance(Ok((obj, raw))) => {
                        delivered += 1;
                        on_instance(obj, raw);
                    }
                    MoveEvent::Instance(Err(e)) => error!("C-MOVE SCP instance error: {e}"),
                    MoveEvent::Total(total) if !total_reported => {
                        total_reported = true;
                        on_total(total);
                    }
                    MoveEvent::Total(_) => {}
                }
            }
            let mut end = scu
                .join()
                .unwrap_or_else(|_| Err(BackendError("C-MOVE: SCU thread panicked".to_owned())))?;
            if delivered == 0 {
                end.add_delivery_hint(&self.move_aet, self.move_port);
            }
            Ok(end)
        })
    }

    /// The SCU side of one C-MOVE: send the C-MOVE-RQ and read C-MOVE-RSPs
    /// until the final one. `on_total` gets the sub-operation count from the
    /// first Pending response that carries the counters.
    #[tracing::instrument(
        name = "dimse.op",
        skip_all,
        fields(op = "C-MOVE", level = if sop_uid.is_some() { "IMAGE" } else { "SERIES" })
    )]
    fn cmove_exchange(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: Option<&str>,
        msg_id: u16,
        on_total: &mut dyn FnMut(usize),
    ) -> Result<MoveEnd, BackendError> {
        let _permit = self.acquire_assoc_permit();

        let mut assoc = establish_dimse_assoc(
            with_read_timeout(
                base_assoc_opts(&self.config)
                    .max_pdu_length(self.config.max_pdu_length)
                    .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                    .with_abstract_syntax(STUDY_ROOT_MOVE),
                self.config.response_timeout_secs,
            ),
            &self.config,
            "C-MOVE",
        )?;

        let move_pc = assoc
            .presentation_contexts()
            .first()
            .cloned()
            .ok_or_else(|| BackendError("C-MOVE: no presentation context accepted".to_owned()))?;

        let level = if sop_uid.is_some() { "IMAGE" } else { "SERIES" };
        let mut elems: Vec<DataElement<InMemDicomObject>> = vec![
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, level),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study_uid),
            DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series_uid),
        ];
        if let Some(sop) = sop_uid {
            elems.push(DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, sop));
        }
        let id_obj = InMemDicomObject::from_element_iter(elems);
        let id_bytes = encode_dataset(&id_obj, &move_pc.transfer_syntax)?;

        assoc
            .send(&Pdu::PData {
                data: vec![
                    PDataValue {
                        presentation_context_id: move_pc.id,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: build_cmove_rq(STUDY_ROOT_MOVE, &self.move_aet, msg_id),
                    },
                    PDataValue {
                        presentation_context_id: move_pc.id,
                        value_type: PDataValueType::Data,
                        is_last: true,
                        data: id_bytes,
                    },
                ],
            })
            .map_err(|e| BackendError(format!("C-MOVE: send RQ: {e}")))?;

        // Process C-MOVE-RSP messages until final status.
        let mut total_reported = false;
        let end = loop {
            match assoc.receive() {
                Ok(Pdu::PData { data }) => {
                    let (cmd_pdv, _) = split_command_data(data);
                    let Some((_, cmd_bytes)) = cmd_pdv else {
                        continue;
                    };
                    let (_, status, _) = parse_command_field_status(&cmd_bytes)?;
                    match status {
                        0xFF00 | 0xFF01 => {
                            if !total_reported && let Some(total) = pending_total(&cmd_bytes) {
                                total_reported = true;
                                on_total(total);
                            }
                        }
                        s => {
                            let detail = status_detail(s, &cmd_bytes);
                            if is_failure_status(s) {
                                error!("C-MOVE {level} failed: {detail}");
                            } else if s != 0x0000 {
                                warn!("C-MOVE {level} warning: {detail}");
                            }
                            break MoveEnd::Status {
                                status: s,
                                detail,
                                failed_subops: final_failed_subops(&cmd_bytes),
                            };
                        }
                    }
                }
                Ok(Pdu::ReleaseRQ) => {
                    let _ = assoc.send(&Pdu::ReleaseRP);
                    break MoveEnd::Cut;
                }
                Ok(Pdu::ReleaseRP) | Ok(Pdu::AbortRQ { .. }) => break MoveEnd::Cut,
                Err(e) => {
                    return Err(BackendError(format!("C-MOVE: receive response: {e}")));
                }
                Ok(_) => {}
            }
        };
        let _ = assoc.release();
        Ok(end)
    }
}

/// Total sub-operations stated by a Pending C-MOVE-RSP: the sum of the
/// remaining, completed, failed and warning counters. `None` when the archive
/// leaves the counters out (they are optional in Pending responses) or states
/// zero.
/// Number of Failed Sub-operations of a final C-MOVE-RSP; 0 when absent.
fn final_failed_subops(cmd_bytes: &[u8]) -> u16 {
    decode_implicit_le(cmd_bytes)
        .map(|cmd| get_u16(&cmd, tags::NUMBER_OF_FAILED_SUBOPERATIONS))
        .unwrap_or(0)
}

fn pending_total(cmd_bytes: &[u8]) -> Option<usize> {
    let cmd = decode_implicit_le(cmd_bytes).ok()?;
    cmd.element(tags::NUMBER_OF_REMAINING_SUBOPERATIONS).ok()?;
    let total = [
        tags::NUMBER_OF_REMAINING_SUBOPERATIONS,
        tags::NUMBER_OF_COMPLETED_SUBOPERATIONS,
        tags::NUMBER_OF_FAILED_SUBOPERATIONS,
        tags::NUMBER_OF_WARNING_SUBOPERATIONS,
    ]
    .into_iter()
    .map(|tag| usize::from(get_u16(&cmd, tag)))
    .sum::<usize>();
    (total > 0).then_some(total)
}

impl DimseBackend {
    /// C-MOVE Push: issue C-MOVE-RQ to the source SCP with `destination_aet` as the
    /// Move Destination. The source SCP delivers instances directly to that AET.
    /// The browser does NOT open a local SCP listener — it only reads RSP counters.
    pub(super) fn do_cmove_push(
        &self,
        scope: &CMovePushScope,
        destination_aet: &str,
        on_progress: &mut dyn FnMut(CMovePushProgress),
    ) -> Result<(), BackendError> {
        let msg_id = self
            .move_msg_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _permit = self.acquire_assoc_permit();

        let mut assoc = establish_dimse_assoc(
            with_read_timeout(
                base_assoc_opts(&self.config)
                    .max_pdu_length(self.config.max_pdu_length)
                    .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                    .with_abstract_syntax(STUDY_ROOT_MOVE),
                self.config.response_timeout_secs,
            ),
            &self.config,
            "C-MOVE Push",
        )?;

        let move_pc = assoc
            .presentation_contexts()
            .first()
            .cloned()
            .ok_or_else(|| {
                BackendError("C-MOVE Push: no presentation context accepted".to_owned())
            })?;

        // Build identifier dataset based on scope.
        let level = if scope.sop_uid.is_some() {
            "IMAGE"
        } else if scope.series_uid.is_some() {
            "SERIES"
        } else {
            "STUDY"
        };
        let mut elems: Vec<DataElement<InMemDicomObject>> = vec![
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, level),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, scope.study_uid.as_str()),
        ];
        if let Some(series) = &scope.series_uid {
            elems.push(DataElement::new(
                tags::SERIES_INSTANCE_UID,
                VR::UI,
                series.as_str(),
            ));
        }
        if let Some(sop) = &scope.sop_uid {
            elems.push(DataElement::new(
                tags::SOP_INSTANCE_UID,
                VR::UI,
                sop.as_str(),
            ));
        }
        let id_obj = InMemDicomObject::from_element_iter(elems);
        let id_bytes = encode_dataset(&id_obj, &move_pc.transfer_syntax)?;

        assoc
            .send(&Pdu::PData {
                data: vec![
                    PDataValue {
                        presentation_context_id: move_pc.id,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        // Use destination_aet, not self.move_aet.
                        data: build_cmove_rq(STUDY_ROOT_MOVE, destination_aet, msg_id),
                    },
                    PDataValue {
                        presentation_context_id: move_pc.id,
                        value_type: PDataValueType::Data,
                        is_last: true,
                        data: id_bytes,
                    },
                ],
            })
            .map_err(|e| BackendError(format!("C-MOVE Push: send RQ: {e}")))?;

        info!(
            "C-MOVE Push: sent RQ → {destination_aet} for study={}",
            scope.study_uid
        );

        // Read C-MOVE-RSP PDUs until terminal status, emitting progress on each pending.
        let mut final_status = 0u16;
        'recv: loop {
            match assoc.receive() {
                Ok(Pdu::PData { data }) => {
                    let (cmd_pdv, _) = split_command_data(data);
                    if let Some((_, cmd_bytes)) = cmd_pdv {
                        let (_, status, _) = parse_command_field_status(&cmd_bytes)?;

                        // Extract sub-operation counters from the command dataset.
                        let cmd_obj = match decode_implicit_le(&cmd_bytes) {
                            Ok(o) => o,
                            Err(_) => {
                                final_status = status;
                                break 'recv;
                            }
                        };
                        let progress = CMovePushProgress {
                            remaining: get_u16(&cmd_obj, tags::NUMBER_OF_REMAINING_SUBOPERATIONS),
                            completed: get_u16(&cmd_obj, tags::NUMBER_OF_COMPLETED_SUBOPERATIONS),
                            failed: get_u16(&cmd_obj, tags::NUMBER_OF_FAILED_SUBOPERATIONS),
                            warning: get_u16(&cmd_obj, tags::NUMBER_OF_WARNING_SUBOPERATIONS),
                            status,
                        };

                        match status {
                            0xFF00 | 0xFF01 => {
                                on_progress(progress);
                            }
                            0x0000 => {
                                on_progress(progress);
                                final_status = status;
                                break 'recv;
                            }
                            0xB000 | 0xB006 | 0xB007 => {
                                on_progress(progress);
                                final_status = status;
                                break 'recv;
                            }
                            s => {
                                warn!("C-MOVE Push error status: 0x{s:04X}");
                                on_progress(progress);
                                final_status = s;
                                break 'recv;
                            }
                        }
                    }
                }
                Ok(Pdu::ReleaseRQ) => {
                    let _ = assoc.send(&Pdu::ReleaseRP);
                    break 'recv;
                }
                Ok(Pdu::ReleaseRP) | Ok(Pdu::AbortRQ { .. }) | Err(_) => break 'recv,
                Ok(_) => {}
            }
        }
        let _ = assoc.release();

        if final_status == 0x0000 || final_status == 0xB000 || final_status == 0xB006 {
            Ok(())
        } else if final_status == 0 {
            // Association closed before terminal RSP.
            Ok(())
        } else {
            Err(BackendError(format!(
                "C-MOVE Push failed: status 0x{final_status:04X}"
            )))
        }
    }
}

impl CMovePushCapable for super::DimseBackend {
    fn cmove_push(
        &self,
        scope: &CMovePushScope,
        destination_aet: &str,
        on_progress: &mut dyn FnMut(CMovePushProgress),
    ) -> Result<(), BackendError> {
        self.do_cmove_push(scope, destination_aet, on_progress)
    }

    fn supports_instance_push(&self) -> bool {
        !self.skips_image_level_move()
    }
}

// ── Persistent C-MOVE SCP ────────────────────────────────────────────────────

/// The listener's TLS setup, for a connection that uses TLS (plan-70 §3,
/// step 5). It presents the connection's own certificate.
pub(super) struct ScpTls {
    /// Outside ATNA mode: a client certificate is verified when the archive
    /// sends one, not required.
    optional: Arc<rustls::ServerConfig>,
    /// In ATNA mode: a client certificate is required. An error when no
    /// trust anchor exists to verify one against.
    required: Result<Arc<rustls::ServerConfig>, String>,
}

impl ScpTls {
    /// `None` for a connection without TLS. `Err` when it uses TLS but its
    /// certificate cannot serve as the listener's: TLS associations are then
    /// refused with that reason.
    pub(super) fn for_connection(config: &DimseConfig) -> Result<Option<Self>, String> {
        if !is_dimse_tls_enabled(config) {
            return Ok(None);
        }
        let non_blank = |s: &Option<String>| {
            s.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let cert = non_blank(&config.tls_client_cert)
            .ok_or("the connection has no certificate, which the C-MOVE listener would present")?;
        let key = non_blank(&config.tls_client_key);
        let load = || {
            crate::backend::tls::load_client_identity(&cert, key.as_deref())
                .map_err(|e| format!("certificate: {e}"))
        };
        let build = crate::backend::tls::build_rustls_server_config;
        Ok(Some(Self {
            optional: build(load()?, false)?,
            required: load().and_then(|id| build(id, true)),
        }))
    }
}

/// The first byte of a TLS handshake record. A plain association starts
/// with an A-ASSOCIATE-RQ PDU (type 0x01).
const TLS_HANDSHAKE_RECORD: u8 = 0x16;
/// How long a peer may take to send its first byte.
const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(30);

/// Whether the peer opens with a TLS handshake; `None` when it closed or
/// sent nothing in time.
fn opens_with_tls(stream: &TcpStream) -> Option<bool> {
    stream.set_read_timeout(Some(FIRST_BYTE_TIMEOUT)).ok()?;
    let mut first = [0u8; 1];
    let n = stream.peek(&mut first).ok()?;
    stream.set_read_timeout(None).ok()?;
    (n == 1).then_some(first[0] == TLS_HANDSHAKE_RECORD)
}

/// Receive data PDVs from a `ServerAssociation` until `is_last = true`.
fn collect_scp_data_pdus<S: Read + Write + CloseSocket>(
    assoc: &mut ServerAssociation<S>,
    initial: Vec<u8>,
) -> Result<Vec<u8>, BackendError> {
    let mut all: Vec<u8> = initial;
    loop {
        match assoc
            .receive()
            .map_err(|e| BackendError(format!("SCP receive data PDU: {e}")))?
        {
            Pdu::PData { data } => {
                let mut done = false;
                for pdv in data {
                    if pdv.value_type == PDataValueType::Data {
                        all.extend_from_slice(&pdv.data);
                        if pdv.is_last {
                            done = true;
                        }
                    }
                }
                if done {
                    return Ok(all);
                }
            }
            _ => {
                return Err(BackendError(
                    "SCP: expected P-DATA for dataset fragment".to_owned(),
                ));
            }
        }
    }
}

/// Persistent C-MOVE SCP thread. Accepts incoming connections and spawns a
/// handler thread per connection. Exits when `stop_rx` is disconnected
/// (i.e. when `DimseBackend` is dropped).
pub(super) fn run_shared_cmove_scp(
    listener: std::net::TcpListener,
    move_aet: String,
    max_pdu: u32,
    scp: Arc<SharedCmoveScp>,
    tls: Option<Arc<Result<ScpTls, String>>>,
    stop_rx: std::sync::mpsc::Receiver<()>,
) {
    accept_cmove_scp_connections(
        listener,
        move_aet,
        max_pdu,
        scp,
        tls,
        crate::audit::is_enabled,
        stop_rx,
    );
}

/// [`run_shared_cmove_scp`] with the ATNA-mode switch given (the tests'
/// own, since the real one is process-wide). It is asked per connection, so
/// switching ATNA mode on takes effect at the next association.
fn accept_cmove_scp_connections(
    listener: std::net::TcpListener,
    move_aet: String,
    max_pdu: u32,
    scp: Arc<SharedCmoveScp>,
    tls: Option<Arc<Result<ScpTls, String>>>,
    atna_mode: fn() -> bool,
    stop_rx: std::sync::mpsc::Receiver<()>,
) {
    loop {
        match listener.accept() {
            Ok((stream, addr)) => {
                info!("[C-MOVE SCP] accepted connection from {addr}");
                if let Err(e) = stream.set_nonblocking(false) {
                    warn!("[C-MOVE SCP] set_blocking failed: {e}");
                    continue;
                }
                let scp = Arc::clone(&scp);
                let aet = move_aet.clone();
                let tls = tls.clone();
                let atna = atna_mode();
                std::thread::spawn(move || {
                    handle_cmove_scp_connection(stream, aet, max_pdu, scp, tls.as_deref(), atna);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                match stop_rx.try_recv() {
                    Ok(_) | Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                error!("[C-MOVE SCP] accept error: {e}");
                return;
            }
        }
    }
}

/// Handle one incoming connection from a remote SCU executing a C-MOVE: plain
/// or TLS, as the peer opens it. In ATNA mode only TLS with a client
/// certificate is accepted (plan-70 §3); a refusal is audited as a Node
/// Authentication failure.
fn handle_cmove_scp_connection(
    stream: TcpStream,
    move_aet: String,
    max_pdu: u32,
    scp: Arc<SharedCmoveScp>,
    tls: Option<&Result<ScpTls, String>>,
    atna: bool,
) {
    let peer = stream
        .peer_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "unknown peer".to_owned());
    let refuse = |why: String| {
        warn!("[C-MOVE SCP] refused an association from {peer}: {why}");
        crate::backend::tls::audit_node_authentication_failure(
            &peer,
            "Inbound DIMSE association (C-MOVE)",
            &why,
        );
    };
    let Some(wants_tls) = opens_with_tls(&stream) else {
        debug!("[C-MOVE SCP] {peer} sent nothing");
        return;
    };

    let mut scp_opts = ServerAssociationOptions::new()
        .ae_title(move_aet.as_str())
        .accept_any()
        .promiscuous(true)
        .max_pdu_length(max_pdu);
    for &sc in STORAGE_CLASSES {
        scp_opts = scp_opts.with_abstract_syntax(sc);
    }

    if !wants_tls {
        if atna {
            return refuse(
                "ATNA mode requires TLS with a client certificate; the peer opened a plain \
                 association"
                    .to_owned(),
            );
        }
        match scp_opts.establish(stream) {
            Ok(assoc) => serve_cmove_scp_association(assoc, &scp),
            Err(e) => error!("[C-MOVE SCP] establish failed: {}", error_chain(&e)),
        }
        return;
    }

    let config = match tls {
        None => {
            return refuse(
                "the peer opened TLS, but this connection does not use TLS (enable DIMSE over \
                 TLS)"
                    .to_owned(),
            );
        }
        Some(Err(e)) => return refuse(format!("TLS is not available: {e}")),
        Some(Ok(t)) if atna => match &t.required {
            Ok(c) => Arc::clone(c),
            Err(e) => return refuse(format!("TLS is not available: {e}")),
        },
        Some(Ok(t)) => Arc::clone(&t.optional),
    };
    match scp_opts.tls_config(config).establish_tls(stream) {
        Ok(assoc) => {
            info!("[C-MOVE SCP] TLS association from {peer}");
            serve_cmove_scp_association(assoc, &scp);
        }
        Err(e) => refuse(format!("TLS association failed: {}", error_chain(&e))),
    }
}

/// Serve one established association: route each C-STORE-RQ to the waiting
/// `do_cmove` call via `MoveOriginatorMessageID` (0000,1031).
fn serve_cmove_scp_association<S: Read + Write + CloseSocket>(
    mut scp_assoc: ServerAssociation<S>,
    scp: &SharedCmoveScp,
) {
    'conn: loop {
        match scp_assoc.receive() {
            Ok(Pdu::PData { data }) => {
                let (cmd_pdv, data_pdv) = split_command_data(data);
                let Some((cmd_pc_id, cmd_bytes)) = cmd_pdv else {
                    continue 'conn;
                };

                let cmd_obj = match decode_implicit_le(&cmd_bytes) {
                    Ok(o) => o,
                    Err(e) => {
                        error!("[C-MOVE SCP] command parse error: {e}");
                        continue 'conn;
                    }
                };

                if get_u16(&cmd_obj, tags::COMMAND_FIELD) != CF_C_STORE_RQ {
                    continue 'conn;
                }

                let move_orig_msg_id = get_u16(&cmd_obj, tags::MOVE_ORIGINATOR_MESSAGE_ID);
                let sop_class = get_str(&cmd_obj, tags::AFFECTED_SOP_CLASS_UID);
                let sop_instance = get_str(&cmd_obj, tags::AFFECTED_SOP_INSTANCE_UID);
                let store_msg_id = get_u16(&cmd_obj, tags::MESSAGE_ID);
                let has_dataset = cmd_obj
                    .element(tags::COMMAND_DATA_SET_TYPE)
                    .ok()
                    .and_then(|e| e.value().to_int::<u16>().ok())
                    .unwrap_or(NO_DATASET)
                    != NO_DATASET;

                let store_data = match data_pdv {
                    Some((_, d, true)) => d,
                    Some((_, initial, false)) => {
                        match collect_scp_data_pdus(&mut scp_assoc, initial) {
                            Ok(d) => d,
                            Err(e) => {
                                error!("[C-MOVE SCP] data collect error: {e}");
                                continue 'conn;
                            }
                        }
                    }
                    None if has_dataset => {
                        match collect_scp_data_pdus(&mut scp_assoc, Vec::new()) {
                            Ok(d) => d,
                            Err(e) => {
                                error!("[C-MOVE SCP] data collect error: {e}");
                                continue 'conn;
                            }
                        }
                    }
                    None => Vec::new(),
                };

                let store_ts = find_pc_ts(scp_assoc.presentation_contexts(), cmd_pc_id)
                    .unwrap_or_else(|| IMPLICIT_VR_LE.to_owned());

                // Route to the waiting do_cmove call by MoveOriginatorMessageID.
                // Clone the sink while holding the lock, then send without it.
                let sink = scp.channels.lock().unwrap().get(&move_orig_msg_id).cloned();
                let keep_bytes = sink.as_ref().is_some_and(|s| s.keep_bytes);
                let parsed = parse_as_dcm_object(&store_data, &store_ts, &sop_class, &sop_instance)
                    .map_err(|e| e.0)
                    .map(|obj| {
                        let raw = keep_bytes
                            .then(|| part10_with_meta(obj.meta(), &store_data))
                            .and_then(|r| {
                                r.map_err(|e| warn!("[C-MOVE SCP] bytes not kept: {e}"))
                                    .ok()
                            })
                            .map(Bytes::from);
                        (obj, raw)
                    });
                drop(store_data);

                match sink {
                    Some(sink) => {
                        let _ = sink.tx.send(MoveEvent::Instance(parsed));
                    }
                    None => warn!(
                        "[C-MOVE SCP] no channel for MoveOriginatorMessageID={move_orig_msg_id}"
                    ),
                }

                // Always respond success so the remote SCU continues.
                let rsp = build_cstore_rsp(&sop_class, &sop_instance, store_msg_id, 2);
                let _ = scp_assoc.send(&Pdu::PData {
                    data: vec![PDataValue {
                        presentation_context_id: cmd_pc_id,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: rsp,
                    }],
                });
            }
            Ok(Pdu::ReleaseRQ) => {
                let _ = scp_assoc.send(&Pdu::ReleaseRP);
                break 'conn;
            }
            Ok(Pdu::ReleaseRP) | Ok(Pdu::AbortRQ { .. }) | Err(_) => break 'conn,
            Ok(_) => {}
        }
    }
}

#[cfg(test)]
mod tls_tests;

#[cfg(test)]
mod tests {
    use super::super::pdu::{
        CF_C_FIND_RQ, CF_C_MOVE_RQ, CF_C_STORE_RSP, STUDY_ROOT_FIND, build_command, decode_dataset,
    };
    use super::super::pdu::{encode_ae, encode_u16, encode_ui};
    use super::*;
    use crate::config::{DimseConfig, RetrieveMethod};
    use dicom_ul::association::client::ClientAssociationOptions;
    use std::net::TcpListener;
    use std::sync::mpsc::Receiver;

    const CT_IMAGE: &str = "1.2.840.10008.5.1.4.1.1.2";
    const CF_C_MOVE_RSP: u16 = 0x8021;
    const CF_C_FIND_RSP: u16 = 0x8020;
    const MOVE_AET: &str = "BROWSER_MOVE";

    /// One retrieve request as the fake archive saw it.
    #[derive(Debug, Clone, Default)]
    struct SeenRq {
        command_field: u16,
        level: String,
        sop_uid: String,
        move_destination: String,
    }

    /// How the fake archive answers one C-MOVE-RQ.
    #[derive(Default)]
    struct Answer {
        /// SOP Instance UIDs pushed to the move destination.
        push: Vec<&'static str>,
        /// Status of the final C-MOVE-RSP.
        status: u16,
        /// Error Comment of the final C-MOVE-RSP, if any.
        error_comment: Option<&'static str>,
        /// Number of Failed Sub-operations stated by the final C-MOVE-RSP.
        failed: Option<u16>,
    }

    /// What the fake archive observed.
    #[derive(Debug, Default)]
    struct ArchiveSaw {
        requests: Vec<SeenRq>,
        /// Status of every C-STORE-RSP the viewer sent.
        store_rsp_status: Vec<u16>,
        /// The viewer had handed an instance to its caller before the archive
        /// sent the final C-MOVE-RSP.
        streamed: bool,
    }

    /// A port that was free a moment ago, for the viewer's C-MOVE listener.
    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    /// A scripted C-MOVE archive on a local port. It serves `associations`
    /// associations one after another and records each request. A C-MOVE-RQ
    /// is answered by `answer`: a Pending response stating the sub-operation
    /// count, the pushed instances on one C-STORE association to the move
    /// destination (tagged with the request's MessageID as
    /// MoveOriginatorMessageID), then the final response. With `delivered`,
    /// the final response waits (bounded) until the viewer reports an
    /// instance handed on. Anything but a C-MOVE-RQ (a C-GET-RQ) is aborted.
    ///
    /// A C-FIND-RQ (the series size check) is answered with `series_count` as
    /// NumberOfSeriesRelatedInstances.
    fn scripted_archive(
        move_port: u16,
        associations: usize,
        answer: impl Fn(&SeenRq) -> Answer + Send + 'static,
        delivered: Option<Receiver<()>>,
        series_count: u16,
    ) -> (String, std::thread::JoinHandle<ArchiveSaw>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let archive = std::thread::spawn(move || {
            let mut saw = ArchiveSaw::default();
            for _ in 0..associations {
                let (stream, _) = listener.accept().unwrap();
                let mut assoc = ServerAssociationOptions::new()
                    .accept_any()
                    .promiscuous(true)
                    .with_abstract_syntax(STUDY_ROOT_MOVE)
                    .establish(stream)
                    .unwrap();
                let pcs = assoc.presentation_contexts().to_vec();

                let request = assoc.receive().unwrap();
                let Pdu::PData { data } = request else {
                    panic!("expected a retrieve request, got {request:?}");
                };
                let (command, identifier) = split_command_data(data);
                let (rq_pc, command) = command.expect("request command");
                let command = decode_implicit_le(&command).unwrap();
                let mut rq = SeenRq {
                    command_field: get_u16(&command, tags::COMMAND_FIELD),
                    ..SeenRq::default()
                };
                if rq.command_field == CF_C_FIND_RQ {
                    answer_series_count(&mut assoc, &pcs, rq_pc, identifier, series_count);
                    saw.requests.push(rq);
                    continue;
                }
                if rq.command_field != CF_C_MOVE_RQ {
                    saw.requests.push(rq);
                    let _ = assoc.abort();
                    continue;
                }
                let move_msg_id = get_u16(&command, tags::MESSAGE_ID);
                rq.move_destination = get_str(&command, tags::MOVE_DESTINATION);
                let (_, identifier, _) = identifier.expect("request identifier");
                let identifier =
                    decode_dataset(&identifier, &find_pc_ts(&pcs, rq_pc).unwrap()).unwrap();
                rq.level = get_str(&identifier, tags::QUERY_RETRIEVE_LEVEL);
                rq.sop_uid = get_str(&identifier, tags::SOP_INSTANCE_UID);
                let Answer {
                    push,
                    status,
                    error_comment,
                    failed,
                } = answer(&rq);
                saw.requests.push(rq.clone());

                let rsp = |status: u16, remaining: Option<u16>, final_rsp: bool| {
                    let mut elements = vec![
                        (
                            tags::AFFECTED_SOP_CLASS_UID,
                            VR::UI,
                            encode_ui(STUDY_ROOT_MOVE),
                        ),
                        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_MOVE_RSP)),
                        (
                            tags::MESSAGE_ID_BEING_RESPONDED_TO,
                            VR::US,
                            encode_u16(move_msg_id),
                        ),
                        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(NO_DATASET)),
                        (tags::STATUS, VR::US, encode_u16(status)),
                    ];
                    if let Some(remaining) = remaining {
                        elements.extend([
                            (
                                tags::NUMBER_OF_REMAINING_SUBOPERATIONS,
                                VR::US,
                                encode_u16(remaining),
                            ),
                            (
                                tags::NUMBER_OF_COMPLETED_SUBOPERATIONS,
                                VR::US,
                                encode_u16(0),
                            ),
                            (tags::NUMBER_OF_FAILED_SUBOPERATIONS, VR::US, encode_u16(0)),
                            (tags::NUMBER_OF_WARNING_SUBOPERATIONS, VR::US, encode_u16(0)),
                        ]);
                    }
                    if final_rsp {
                        if let Some(comment) = error_comment {
                            let mut lo = comment.as_bytes().to_vec();
                            if lo.len() % 2 == 1 {
                                lo.push(b' ');
                            }
                            elements.push((tags::ERROR_COMMENT, VR::LO, lo));
                        }
                        if let Some(failed) = failed {
                            elements.push((
                                tags::NUMBER_OF_FAILED_SUBOPERATIONS,
                                VR::US,
                                encode_u16(failed),
                            ));
                        }
                    }
                    Pdu::PData {
                        data: vec![PDataValue {
                            presentation_context_id: rq_pc,
                            value_type: PDataValueType::Command,
                            is_last: true,
                            data: build_command(&elements),
                        }],
                    }
                };

                if !push.is_empty() {
                    assoc
                        .send(&rsp(0xFF00, Some(push.len() as u16), false))
                        .unwrap();
                    push_instances(
                        move_port,
                        &rq.move_destination,
                        move_msg_id,
                        &push,
                        &mut saw,
                    );
                    if let Some(delivered) = &delivered {
                        saw.streamed = delivered.recv_timeout(Duration::from_secs(5)).is_ok();
                    }
                }
                assoc.send(&rsp(status, None, true)).unwrap();
                if let Ok(Pdu::ReleaseRQ) = assoc.receive() {
                    let _ = assoc.send(&Pdu::ReleaseRP);
                }
            }
            saw
        });
        (addr, archive)
    }

    /// Answer a SERIES-level C-FIND with one Pending result stating
    /// NumberOfSeriesRelatedInstances, then Success, then the release.
    fn answer_series_count(
        assoc: &mut ServerAssociation<std::net::TcpStream>,
        pcs: &[dicom_ul::pdu::PresentationContextNegotiated],
        pc: u8,
        identifier: Option<(u8, Vec<u8>, bool)>,
        count: u16,
    ) {
        let ts = find_pc_ts(pcs, pc).unwrap();
        let (_, identifier, _) = identifier.expect("C-FIND identifier");
        let mut result = decode_dataset(&identifier, &ts).unwrap();
        result.put(DataElement::new(
            tags::NUMBER_OF_SERIES_RELATED_INSTANCES,
            VR::IS,
            count.to_string(),
        ));
        let rsp = |status: u16, has_dataset: bool| {
            build_command(&[
                (
                    tags::AFFECTED_SOP_CLASS_UID,
                    VR::UI,
                    encode_ui(STUDY_ROOT_FIND),
                ),
                (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_FIND_RSP)),
                (tags::MESSAGE_ID_BEING_RESPONDED_TO, VR::US, encode_u16(1)),
                (
                    tags::COMMAND_DATA_SET_TYPE,
                    VR::US,
                    encode_u16(if has_dataset { 0x0001 } else { NO_DATASET }),
                ),
                (tags::STATUS, VR::US, encode_u16(status)),
            ])
        };
        assoc
            .send(&Pdu::PData {
                data: vec![
                    PDataValue {
                        presentation_context_id: pc,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: rsp(0xFF00, true),
                    },
                    PDataValue {
                        presentation_context_id: pc,
                        value_type: PDataValueType::Data,
                        is_last: true,
                        data: encode_dataset(&result, &ts).unwrap(),
                    },
                ],
            })
            .unwrap();
        assoc
            .send(&Pdu::PData {
                data: vec![PDataValue {
                    presentation_context_id: pc,
                    value_type: PDataValueType::Command,
                    is_last: true,
                    data: rsp(0x0000, false),
                }],
            })
            .unwrap();
        if let Ok(Pdu::ReleaseRQ) = assoc.receive() {
            let _ = assoc.send(&Pdu::ReleaseRP);
        }
    }

    /// The C-STORE sub-operations of one C-MOVE, on one association to the
    /// move destination.
    fn push_instances(
        move_port: u16,
        destination: &str,
        move_msg_id: u16,
        sop_uids: &[&str],
        saw: &mut ArchiveSaw,
    ) {
        let mut store = ClientAssociationOptions::new()
            .calling_ae_title("ARCHIVE")
            .called_ae_title(destination)
            .with_abstract_syntax(CT_IMAGE)
            .establish(format!("127.0.0.1:{move_port}"))
            .unwrap();
        let ct_pc = store.presentation_contexts()[0].clone();
        for (n, sop_uid) in sop_uids.iter().enumerate() {
            let instance = InMemDicomObject::from_element_iter([
                DataElement::new(tags::SOP_CLASS_UID, VR::UI, CT_IMAGE),
                DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, *sop_uid),
                DataElement::new(tags::MODALITY, VR::CS, "CT"),
            ]);
            let store_rq = build_command(&[
                (tags::AFFECTED_SOP_CLASS_UID, VR::UI, encode_ui(CT_IMAGE)),
                (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_STORE_RQ)),
                (tags::MESSAGE_ID, VR::US, encode_u16(n as u16 + 1)),
                (tags::PRIORITY, VR::US, encode_u16(0)),
                (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(0x0001)),
                (tags::AFFECTED_SOP_INSTANCE_UID, VR::UI, encode_ui(sop_uid)),
                (
                    tags::MOVE_ORIGINATOR_APPLICATION_ENTITY_TITLE,
                    VR::AE,
                    encode_ae("ARCHIVE"),
                ),
                (
                    tags::MOVE_ORIGINATOR_MESSAGE_ID,
                    VR::US,
                    encode_u16(move_msg_id),
                ),
            ]);
            store
                .send(&Pdu::PData {
                    data: vec![
                        PDataValue {
                            presentation_context_id: ct_pc.id,
                            value_type: PDataValueType::Command,
                            is_last: true,
                            data: store_rq,
                        },
                        PDataValue {
                            presentation_context_id: ct_pc.id,
                            value_type: PDataValueType::Data,
                            is_last: true,
                            data: encode_dataset(&instance, &ct_pc.transfer_syntax).unwrap(),
                        },
                    ],
                })
                .unwrap();
            if let Pdu::PData { data } = store.receive().unwrap()
                && let (Some((_, bytes)), _) = split_command_data(data)
            {
                let (field, status, _) = parse_command_field_status(&bytes).unwrap();
                if field == CF_C_STORE_RSP {
                    saw.store_rsp_status.push(status);
                }
            }
        }
        let _ = store.release();
    }

    fn cmove_backend(address: String, move_port: u16) -> DimseBackend {
        DimseBackend::new(cmove_config(address, move_port))
    }

    fn cmove_config(address: String, move_port: u16) -> DimseConfig {
        DimseConfig {
            address,
            retrieve_method: RetrieveMethod::CMove,
            move_aet: Some(MOVE_AET.to_owned()),
            move_port: Some(move_port),
            // Bounded, so a broken exchange fails the test instead of hanging it.
            response_timeout_secs: 10,
            ..DimseConfig::default()
        }
    }

    fn sop_of(obj: &DefaultDicomObject) -> String {
        received_sop_uid(obj).to_owned()
    }

    /// The regression: batches (RTSTRUCT reference images, KOS references,
    /// the RT bundle scan) went out as C-GET whatever the connection said.
    /// On a C-MOVE connection a single-instance batch must be an IMAGE-level
    /// C-MOVE whose instance comes back through the move listener.
    #[test]
    fn a_batch_on_a_cmove_connection_is_retrieved_by_cmove() {
        let move_port = free_port();
        let (addr, archive) = scripted_archive(
            move_port,
            1,
            |_| Answer {
                push: vec!["1.2.3.4"],
                status: 0x0000,
                ..Answer::default()
            },
            None,
            0,
        );
        let backend = cmove_backend(addr, move_port);
        let items = [InstanceRef::new("1.2.3", "1.2.3.1", "1.2.3.4", CT_IMAGE)];

        let mut got = Vec::new();
        backend
            .get_instance_objects(&items, None, &mut |out| got.push(out.object))
            .expect("batch");
        let saw = archive.join().expect("fake archive");

        assert_eq!(saw.requests.len(), 1, "{saw:?}");
        let rq = &saw.requests[0];
        assert_eq!(rq.command_field, CF_C_MOVE_RQ, "{saw:?}");
        assert_eq!(rq.level, "IMAGE", "{saw:?}");
        assert_eq!(rq.move_destination, MOVE_AET, "{saw:?}");
        assert_eq!(saw.store_rsp_status, [0x0000], "{saw:?}");
        assert_eq!(got.len(), 1);
        assert_eq!(sop_of(&got.remove(0).expect("the instance")), "1.2.3.4");
    }

    /// A series is one SERIES-level move, and its instances reach the caller
    /// while the move is still running — before the final C-MOVE-RSP — so
    /// decoding overlaps the transfer. The Pending response's counters give
    /// the progress total.
    #[test]
    fn a_series_move_streams_and_reports_its_total() {
        let move_port = free_port();
        let (delivered_tx, delivered_rx) = std::sync::mpsc::channel();
        let (addr, archive) = scripted_archive(
            move_port,
            1,
            |_| Answer {
                push: vec!["1.2.3.4", "1.2.3.5"],
                status: 0x0000,
                ..Answer::default()
            },
            Some(delivered_rx),
            0,
        );
        let backend = cmove_backend(addr, move_port);

        let mut total = None;
        let mut got = Vec::new();
        backend
            .get_series_objects_with_total(
                "1.2.3",
                "1.2.3.1",
                &mut |n| total = Some(n),
                &mut |obj| {
                    let _ = delivered_tx.send(());
                    got.push(sop_of(&obj));
                },
            )
            .expect("series");
        let saw = archive.join().expect("fake archive");

        assert_eq!(saw.requests.len(), 1, "{saw:?}");
        assert_eq!(saw.requests[0].level, "SERIES", "{saw:?}");
        assert!(
            saw.streamed,
            "no instance was handed on before the final response"
        );
        assert_eq!(total, Some(2));
        got.sort();
        assert_eq!(got, ["1.2.3.4", "1.2.3.5"]);
    }

    /// An archive that completes an IMAGE-level move without sending anything
    /// is asked again at SERIES level, and only the wanted instance is kept.
    /// After that the connection goes straight to SERIES level.
    #[test]
    fn an_unanswered_image_level_move_falls_back_to_series_level() {
        let move_port = free_port();
        let (addr, archive) = scripted_archive(
            move_port,
            3,
            |rq| match rq.level.as_str() {
                "IMAGE" => Answer {
                    push: vec![],
                    status: 0x0000,
                    ..Answer::default()
                },
                _ => Answer {
                    push: vec!["1.2.3.4", "1.2.3.9"],
                    status: 0x0000,
                    ..Answer::default()
                },
            },
            None,
            0,
        );
        let backend = cmove_backend(addr, move_port);

        let first = backend
            .get_instance_object("1.2.3", "1.2.3.1", "1.2.3.9", CT_IMAGE)
            .expect("fallback");
        let second = backend
            .get_instance_object("1.2.3", "1.2.3.1", "1.2.3.4", CT_IMAGE)
            .expect("series level straight away");
        let saw = archive.join().expect("fake archive");

        assert_eq!(sop_of(&first), "1.2.3.9");
        assert_eq!(sop_of(&second), "1.2.3.4");
        let levels: Vec<&str> = saw.requests.iter().map(|r| r.level.as_str()).collect();
        assert_eq!(levels, ["IMAGE", "SERIES", "SERIES"], "{saw:?}");
    }

    /// ARIA's answer when it cannot connect back to the move destination:
    /// 0xC001 with an Error Comment and one failed sub-operation. The error
    /// the caller sees carries the comment and points at the listener's AE
    /// title and port — not just a bare status code.
    #[test]
    fn a_move_the_archive_cannot_deliver_explains_itself() {
        let move_port = free_port();
        let (addr, archive) = scripted_archive(
            move_port,
            2, // IMAGE level, then the SERIES-level retry
            |_| Answer {
                status: 0xC001,
                error_comment: Some("Failed associating to \"BROWSER_MOVE\""),
                failed: Some(1),
                ..Answer::default()
            },
            None,
            0,
        );
        let backend = cmove_backend(addr, move_port);

        let err = backend
            .get_instance_object("1.2.3", "1.2.3.1", "1.2.3.4", CT_IMAGE)
            .expect_err("nothing was delivered");
        archive.join().expect("fake archive");

        let msg = err.to_string();
        assert!(msg.contains("0xC001 (unable to process)"), "{msg}");
        assert!(
            msg.contains("Failed associating to \"BROWSER_MOVE\""),
            "{msg}"
        );
        assert!(
            msg.contains(&format!("AE \"{MOVE_AET}\", port {move_port}")),
            "{msg}"
        );
    }

    /// An unknown move destination (0xA801) says which AE title to register.
    #[test]
    fn an_unknown_move_destination_names_the_ae_title() {
        let mut end = MoveEnd::Status {
            status: 0xA801,
            detail: "status 0xA801 (move destination unknown)".to_owned(),
            failed_subops: 0,
        };
        end.add_delivery_hint("DICOMBROWSER", 1040);
        let msg = end.describe();
        assert!(
            msg.contains("does not know the move destination \"DICOMBROWSER\""),
            "{msg}"
        );
        assert!(msg.contains("port 1040"), "{msg}");

        // A failure that is not about delivery gets no hint.
        let mut end = MoveEnd::Status {
            status: 0xC000,
            detail: "status 0xC000 (unable to process)".to_owned(),
            failed_subops: 0,
        };
        end.add_delivery_hint("DICOMBROWSER", 1040);
        assert_eq!(end.describe(), "status 0xC000 (unable to process)");
    }

    /// A batch naming every instance of a series (the archive says it holds 2)
    /// is one SERIES-level move instead of one move per image. Anything the
    /// archive sends beyond what the batch asked for is dropped.
    #[test]
    fn a_batch_covering_a_whole_series_is_one_series_level_move() {
        let move_port = free_port();
        let (addr, archive) = scripted_archive(
            move_port,
            2,
            |_| Answer {
                push: vec!["1.2.3.4", "1.2.3.5", "1.2.3.6"],
                status: 0x0000,
                ..Answer::default()
            },
            None,
            2,
        );
        let backend = cmove_backend(addr, move_port);
        let items = [
            InstanceRef::new("1.2.3", "1.2.3.1", "1.2.3.4", CT_IMAGE),
            InstanceRef::new("1.2.3", "1.2.3.1", "1.2.3.5", CT_IMAGE),
        ];

        let mut got: Vec<(usize, String)> = Vec::new();
        backend
            .get_instance_objects(&items, None, &mut |out| {
                let obj = out.object.expect("instance");
                got.push((out.index, sop_of(&obj)));
            })
            .expect("batch");
        let saw = archive.join().expect("fake archive");

        let seen: Vec<(u16, &str)> = saw
            .requests
            .iter()
            .map(|r| (r.command_field, r.level.as_str()))
            .collect();
        assert_eq!(
            seen,
            [(CF_C_FIND_RQ, ""), (CF_C_MOVE_RQ, "SERIES")],
            "{saw:?}"
        );
        got.sort();
        assert_eq!(got, [(0, "1.2.3.4".to_owned()), (1, "1.2.3.5".to_owned())]);
    }

    fn refs(specs: &[(&str, &str)]) -> Vec<InstanceRef> {
        specs
            .iter()
            .map(|(series, sop)| InstanceRef::new("study", *series, *sop, CT_IMAGE))
            .collect()
    }

    /// A series the batch asks for completely is one SERIES-level move; a
    /// partially requested one — a single RT Dose, three images of a large
    /// series — is moved instance by instance, and so is a series whose size
    /// the archive does not state. Series keep the batch's order.
    #[test]
    fn a_batch_moves_only_completely_requested_series_at_series_level() {
        let items = refs(&[
            ("ct", "c1"),
            ("dose", "d1"),
            ("ct", "c2"),
            ("kos", "k1"),
            ("kos", "k2"),
            ("unknown", "u1"),
            ("unknown", "u2"),
        ]);
        let mut asked = Vec::new();
        let units = plan_move_units(&items, true, false, |_, series| {
            asked.push(series.to_owned());
            match series {
                "ct" => Some(2),
                "kos" => Some(500),
                _ => None,
            }
        });

        assert_eq!(
            units,
            [
                MoveUnit::Series(vec![0, 2]),
                MoveUnit::Instance(1),
                MoveUnit::Instance(3),
                MoveUnit::Instance(4),
                MoveUnit::Instance(5),
                MoveUnit::Instance(6),
            ]
        );
        // A single-instance series is one move either way: no count query.
        assert_eq!(asked, ["ct", "kos", "unknown"]);
    }

    /// Parallel-instance mode moves everything instance by instance without
    /// querying counts — unless the archive has shown it cannot serve IMAGE
    /// level, when every multi-instance series has to go at SERIES level.
    #[test]
    fn parallel_mode_plans_instances_unless_image_level_is_unsupported() {
        let items = refs(&[("ct", "c1"), ("ct", "c2"), ("dose", "d1")]);
        let no_count = |_: &str, _: &str| -> Option<usize> { panic!("count queried") };

        assert_eq!(
            plan_move_units(&items, false, false, no_count),
            [
                MoveUnit::Instance(0),
                MoveUnit::Instance(1),
                MoveUnit::Instance(2)
            ]
        );
        assert_eq!(
            plan_move_units(&items, false, true, no_count),
            [MoveUnit::Series(vec![0, 1]), MoveUnit::Instance(2)]
        );
    }

    /// Every C-MOVE retrieval runs up to `max_associations` at once; the
    /// retrieve mode picks the level, not the width.
    #[test]
    fn cmove_parallelism_is_max_associations_in_both_modes() {
        for mode in [RetrieveMode::SeriesGet, RetrieveMode::ParallelInstanceGet] {
            let config = DimseConfig {
                retrieve_mode: mode,
                max_associations: 4,
                ..cmove_config("127.0.0.1:1".to_owned(), free_port())
            };
            assert_eq!(DimseBackend::new(config).retrieve_parallelism(), 4);
        }

        let cget = DimseConfig {
            retrieve_mode: RetrieveMode::SeriesGet,
            max_associations: 4,
            ..DimseConfig::default()
        };
        assert_eq!(DimseBackend::new(cget).retrieve_parallelism(), 1);
    }
}
