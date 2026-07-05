//! C-MOVE SCU and SCP (shared persistent listener) implementation.

use super::BackendError;
use super::DimseBackend;
use super::assoc::{base_assoc_opts, establish_dimse_assoc, with_read_timeout};
use super::attr::{find_pc_ts, get_str, get_u16};
use super::pdu::decode_implicit_le;
use super::pdu::{
    CF_C_STORE_RQ, IMPLICIT_VR_LE, NO_DATASET, STORAGE_CLASSES, STUDY_ROOT_MOVE, build_cmove_rq,
    build_cstore_rsp, encode_dataset, parse_as_dcm_object, parse_command_field_status,
    split_command_data,
};
use crate::backend::{CMovePushCapable, CMovePushProgress, CMovePushScope};
use dicom_core::{DataElement, Tag, VR};
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use dicom_ul::association::server::{ServerAssociation, ServerAssociationOptions};
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use log::{error, info, warn};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Shared state for the persistent C-MOVE SCP listener.
/// Maps `MoveOriginatorMessageID → result sender` so each concurrent
/// `do_cmove` call receives only its own C-STORE sub-operations.
pub(super) struct SharedCmoveScp {
    pub(super) channels:
        Mutex<HashMap<u16, std::sync::mpsc::Sender<Result<DefaultDicomObject, String>>>>,
}

impl DimseBackend {
    /// C-MOVE: retrieve a single IMAGE-level instance into memory (no temp file).
    pub(super) fn do_cmove_instance(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        let mut result: Option<DefaultDicomObject> = None;
        self.do_cmove(study_uid, series_uid, Some(sop_uid), &mut |obj| {
            result.get_or_insert(obj);
        })?;
        result.ok_or_else(|| BackendError("C-MOVE: no instance received".to_owned()))
    }

    /// C-MOVE: retrieve all instances in a series into memory (no temp files).
    pub(super) fn do_cmove_series(
        &self,
        study_uid: &str,
        series_uid: &str,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        self.do_cmove(study_uid, series_uid, None, on_instance)
    }

    /// Core C-MOVE implementation.
    ///
    /// Registers a per-call result channel with the shared SCP, sends a
    /// C-MOVE-RQ (with a unique MessageID), and delivers each received
    /// DICOM object in-memory to `on_instance` — nothing is written to disk.
    ///
    /// `sop_uid = Some(...)` → IMAGE-level retrieval; `None` → SERIES-level.
    fn do_cmove(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: Option<&str>,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        // Unique MessageID lets the shared SCP route incoming C-STORE sub-ops
        // back to this specific call.
        let msg_id = self.move_msg_counter.fetch_add(1, Ordering::Relaxed);

        let scp = self.cmove_scp.as_ref().ok_or_else(|| {
            BackendError("C-MOVE SCP not available (port bind failed at startup)".to_owned())
        })?;
        let (result_tx, result_rx) =
            std::sync::mpsc::channel::<Result<DefaultDicomObject, String>>();
        scp.channels.lock().unwrap().insert(msg_id, result_tx);

        // Run the SCU side inside a closure so we can always clean up the
        // channel registration regardless of how (or whether) it returns.
        let scu_result: Result<(), BackendError> = (|| {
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
                .ok_or_else(|| {
                    BackendError("C-MOVE: no presentation context accepted".to_owned())
                })?;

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
            'recv: loop {
                match assoc.receive() {
                    Ok(Pdu::PData { data }) => {
                        let (cmd_pdv, _) = split_command_data(data);
                        if let Some((_, cmd_bytes)) = cmd_pdv {
                            let (_, status, _) = parse_command_field_status(&cmd_bytes)?;
                            match status {
                                0x0000 => break 'recv, // complete
                                0xFF00 => {}           // pending, continue
                                s => {
                                    if s & 0xF000 != 0 {
                                        error!("C-MOVE error status: 0x{s:04X}");
                                        break 'recv; // failure
                                    } else {
                                        warn!("C-MOVE warning status: 0x{s:04X}");
                                    }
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
            Ok(())
        })();

        // Deregister channel (drops result_tx from map), then drain received objects.
        scp.channels.lock().unwrap().remove(&msg_id);
        for received in result_rx {
            match received {
                Ok(obj) => on_instance(obj),
                Err(e) => error!("C-MOVE SCP instance error: {e}"),
            }
        }
        scu_result
    }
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
}

// ── Persistent C-MOVE SCP ────────────────────────────────────────────────────

/// Receive data PDVs from a `ServerAssociation` until `is_last = true`.
fn collect_scp_data_pdus(
    assoc: &mut ServerAssociation<std::net::TcpStream>,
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
                std::thread::spawn(move || {
                    handle_cmove_scp_connection(stream, aet, max_pdu, scp);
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

/// Handle one incoming C-STORE connection from a remote SCU executing a C-MOVE.
/// Routes each C-STORE-RQ to the correct `do_cmove` caller via
/// `MoveOriginatorMessageID` (0000,1031).
fn handle_cmove_scp_connection(
    stream: std::net::TcpStream,
    move_aet: String,
    max_pdu: u32,
    scp: Arc<SharedCmoveScp>,
) {
    let mut scp_opts = ServerAssociationOptions::new()
        .ae_title(move_aet.as_str())
        .accept_any()
        .promiscuous(true)
        .max_pdu_length(max_pdu);
    for &sc in STORAGE_CLASSES {
        scp_opts = scp_opts.with_abstract_syntax(sc);
    }

    let mut scp_assoc = match scp_opts.establish(stream) {
        Ok(a) => a,
        Err(e) => {
            error!("[C-MOVE SCP] establish failed: {e}");
            return;
        }
    };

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

                let move_orig_msg_id = get_u16(&cmd_obj, Tag(0x0000, 0x1031));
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

                let parsed = parse_as_dcm_object(&store_data, &store_ts, &sop_class, &sop_instance)
                    .map_err(|e| e.0);

                // Route to the waiting do_cmove call by MoveOriginatorMessageID.
                // Clone the sender while holding the lock, then send without it.
                let tx_opt = scp.channels.lock().unwrap().get(&move_orig_msg_id).cloned();
                match tx_opt {
                    Some(tx) => {
                        let _ = tx.send(parsed);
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
