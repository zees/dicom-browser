//! C-GET SCU implementation (IMAGE-level and SERIES-level).

use super::BackendError;
use super::DimseBackend;
use super::assoc::{base_assoc_opts, establish_dimse_assoc_retrying, with_read_timeout};
use super::attr::{find_pc_ts, get_str, get_u16, log_dataset_elements_until_error};
use super::pdu::decode_implicit_le;
use super::pdu::{
    CF_C_STORE_RQ, IMPLICIT_VR_LE, RT_IMPLICIT_ONLY, STORAGE_CLASSES, STUDY_ROOT_GET,
    build_cget_rq, build_cstore_rsp, collect_data_pdus, encode_dataset, parse_as_dcm_object,
    parse_command_field_status, split_command_data,
};
use crate::backend::{DicomBackend, RetrieveRef, RetrieveOutcome};
use dicom_core::{DataElement, VR};
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use log::{debug, error, info, warn};
use std::time::Duration;

impl DimseBackend {
    /// Perform a C-GET to retrieve one SOP instance. Returns an in-memory DICOM object.
    pub(super) fn do_cget(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
        sop_class_uid: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        // Phase timers (plan-32 §6): separate the round-trip costs (establish,
        // final RSP) from the bytes-on-the-wire cost (transfer) and the CPU
        // cost (parse), so a slow link can be told apart from a slow archive.
        let t_total = std::time::Instant::now();
        let permit = self.acquire_assoc_permit();
        let t_assoc = std::time::Instant::now();
        let mut ms_transfer = 0.0f64;
        let mut ms_parse = 0.0f64;
        let mut ms_wait = 0.0f64;
        let mut bytes = 0usize;

        // Propose Study Root C-GET + common storage SOP classes for sub-ops.
        let mut opts = with_read_timeout(
            base_assoc_opts(&self.config)
                .max_pdu_length(self.config.effective_transfer_pdu_length())
                .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                .with_abstract_syntax(STUDY_ROOT_GET),
            self.config.response_timeout_secs,
        );

        for &sc in STORAGE_CLASSES {
            opts = if RT_IMPLICIT_ONLY.contains(&sc) {
                opts.with_presentation_context(sc, vec![IMPLICIT_VR_LE])
            } else {
                opts.with_abstract_syntax(sc)
            };
        }
        if !STORAGE_CLASSES.contains(&sop_class_uid) {
            opts = if RT_IMPLICIT_ONLY.contains(&sop_class_uid) {
                opts.with_presentation_context(sop_class_uid, vec![IMPLICIT_VR_LE])
            } else {
                opts.with_abstract_syntax(sop_class_uid)
            };
        }

        let mut assoc = establish_dimse_assoc_retrying(opts, &self.config, "C-GET")?;
        let ms_establish = t_assoc.elapsed().as_secs_f64() * 1000.0;
        // The acceptor's max PDU length caps how much data rides in one PDU. A
        // peer that negotiates far below what we proposed throttles a
        // high-latency link hard, and is otherwise invisible.
        debug!(
            "C-GET: established in {ms_establish:.0}ms, PDU proposed={} accepted={}",
            self.config.effective_transfer_pdu_length(),
            assoc.acceptor_max_pdu_length(),
        );

        // Find the presentation context for the C-GET service.
        let get_pc = assoc
            .presentation_contexts()
            .iter()
            // STUDY_ROOT_GET is offered first and gets context ID 1.
            .find(|pc| pc.id == 1)
            .or_else(|| assoc.presentation_contexts().first())
            .cloned()
            .ok_or_else(|| BackendError("No C-GET presentation context accepted".to_owned()))?;

        // Build and send the C-GET-RQ identifier at IMAGE level.
        let id_obj = InMemDicomObject::from_element_iter([
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, "IMAGE"),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study_uid),
            DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series_uid),
            DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, sop_uid),
        ]);
        let id_bytes = encode_dataset(&id_obj, &get_pc.transfer_syntax)?;

        // Send C-GET-RQ command + identifier in a single P-DATA-TF PDU
        // so they go out in one TCP write and avoid a Nagle algorithm delay.
        assoc
            .send(&Pdu::PData {
                data: vec![
                    PDataValue {
                        presentation_context_id: get_pc.id,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: build_cget_rq(STUDY_ROOT_GET, 1),
                    },
                    PDataValue {
                        presentation_context_id: get_pc.id,
                        value_type: PDataValueType::Data,
                        is_last: true,
                        data: id_bytes,
                    },
                ],
            })
            .map_err(|e| BackendError(format!("Send C-GET-RQ: {e}")))?;

        // Process interleaved C-STORE-RQ sub-ops and C-GET-RSP.
        // The first instance received, as (dataset bytes, transfer syntax, SOP
        // class, SOP instance). Parsed only once the association is released.
        let mut received: Option<(Vec<u8>, String, String, String)> = None;

        'recv: loop {
            // Time blocked on the socket = archive think time + one round trip.
            let t_recv = std::time::Instant::now();
            let pdu = assoc
                .receive()
                .map_err(|e| BackendError(format!("Receive: {e}")))?;
            ms_wait += t_recv.elapsed().as_secs_f64() * 1000.0;

            match pdu {
                Pdu::PData { data } => {
                    let (cmd_pdv, data_pdv) = split_command_data(data);
                    if let Some((cmd_pc_id, cmd_bytes)) = cmd_pdv {
                        let (command_field, status, has_dataset) =
                            parse_command_field_status(&cmd_bytes)?;

                        match command_field {
                            CF_C_STORE_RQ => {
                                let t_sub = std::time::Instant::now();
                                let cmd_obj = decode_implicit_le(&cmd_bytes)?;
                                let store_sop_class =
                                    get_str(&cmd_obj, tags::AFFECTED_SOP_CLASS_UID);
                                let store_sop_instance =
                                    get_str(&cmd_obj, tags::AFFECTED_SOP_INSTANCE_UID);
                                let msg_id = get_u16(&cmd_obj, tags::MESSAGE_ID);

                                debug!(
                                    "C-GET sub-op C-STORE-RQ: sop_class={store_sop_class} \
                                     sop_instance={store_sop_instance} pc_id={cmd_pc_id}"
                                );

                                let store_data = match data_pdv {
                                    Some((_, d, true)) => d,
                                    Some((_, initial, false)) => {
                                        collect_data_pdus(&mut assoc, initial)?
                                    }
                                    None if has_dataset => {
                                        collect_data_pdus(&mut assoc, Vec::new())?
                                    }
                                    None => Vec::new(),
                                };

                                ms_transfer += t_sub.elapsed().as_secs_f64() * 1000.0;
                                bytes += store_data.len();
                                debug!("C-GET sub-op dataset: {} bytes", store_data.len());

                                let ts_from_pc =
                                    find_pc_ts(assoc.presentation_contexts(), cmd_pc_id);
                                let store_ts = ts_from_pc
                                    .as_deref()
                                    .unwrap_or_else(|| {
                                        warn!(
                                            "C-GET sub-op: no negotiated TS for pc_id={cmd_pc_id}, \
                                             falling back to Implicit VR LE"
                                        );
                                        IMPLICIT_VR_LE
                                    })
                                    .to_owned();

                                debug!(
                                    "C-GET sub-op transfer syntax: {store_ts} \
                                     (leading bytes: {:02X?})",
                                    store_data.get(..store_data.len().min(8)).unwrap_or(&[])
                                );

                                // Acknowledge as soon as the data is in. The response
                                // is success either way, so parsing first only kept
                                // the archive — and this association — waiting on our
                                // CPU; the object is parsed after the release below.
                                let rsp = build_cstore_rsp(
                                    &store_sop_class,
                                    &store_sop_instance,
                                    msg_id,
                                    2,
                                );
                                let _ = assoc.send(&Pdu::PData {
                                    data: vec![PDataValue {
                                        presentation_context_id: cmd_pc_id,
                                        value_type: PDataValueType::Command,
                                        is_last: true,
                                        data: rsp,
                                    }],
                                });

                                // Keep only the first received instance.
                                if received.is_none() {
                                    received = Some((
                                        store_data,
                                        store_ts,
                                        store_sop_class,
                                        store_sop_instance,
                                    ));
                                } else {
                                    debug!(
                                        "C-GET sub-op: ignoring duplicate C-STORE for \
                                         sop_instance={store_sop_instance} (instance already received)"
                                    );
                                }
                            }
                            _cf_c_get_rsp => {
                                match status {
                                    0x0000 => {
                                        debug!("C-GET complete (status 0x0000)");
                                        break 'recv;
                                    }
                                    0xFF00 => {} // pending, continue
                                    s => {
                                        if s & 0xF000 != 0 {
                                            error!("C-GET error status: 0x{s:04X}");
                                            break 'recv; // failure
                                        } else {
                                            warn!("C-GET warning status: 0x{s:04X}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Pdu::ReleaseRQ => {
                    // Server initiated A-RELEASE simultaneously after the final
                    // C-GET-RSP. Respond so it can free the association slot.
                    let _ = assoc.send(&Pdu::ReleaseRP);
                    debug!("C-GET: server released association (ReleaseRQ)");
                    break 'recv;
                }
                Pdu::ReleaseRP | Pdu::AbortRQ { .. } => {
                    debug!("C-GET: association closed by peer");
                    break 'recv;
                }
                pdu => {
                    warn!(
                        "C-GET: unexpected PDU type, breaking: {:?}",
                        std::mem::discriminant(&pdu)
                    );
                    break 'recv;
                }
            }
        }

        let _ = assoc.release();

        // Yield before releasing the semaphore permit so the OS network stack
        // has a chance to flush the TCP teardown. Without this, the server
        // briefly sees N+1 simultaneous associations (the old one still closing
        // and the new one already opening) and rejects with "local limit exceeded".
        std::thread::yield_now();
        drop(permit);

        // Parse only now: the archive has its acknowledgement, the association
        // is released and its slot is free for the next retrieval — for a 7.5 MB
        // structure set the parse is ~170 ms none of them has to wait for.
        let mut result: Option<DefaultDicomObject> = None;
        if let Some((store_data, store_ts, store_sop_class, store_sop_instance)) = received {
            let t_parse = std::time::Instant::now();
            let parsed = parse_as_dcm_object(
                &store_data,
                &store_ts,
                &store_sop_class,
                &store_sop_instance,
            );
            ms_parse += t_parse.elapsed().as_secs_f64() * 1000.0;
            match parsed {
                Ok(obj) => result = Some(obj),
                Err(e) => {
                    let tail_offset = store_data.len().saturating_sub(32);
                    warn!(
                        "C-GET parse error: {e}\n  \
                         sop_class={store_sop_class}\n  \
                         sop_instance={store_sop_instance}\n  \
                         ts={store_ts}\n  \
                         total_bytes={}\n  \
                         leading={:02X?}\n  \
                         trailing (last 32)={:02X?}",
                        store_data.len(),
                        store_data.get(..store_data.len().min(32)).unwrap_or(&[]),
                        store_data.get(tail_offset..).unwrap_or(&[]),
                    );
                    debug!("C-GET parse error — streaming element dump:");
                    log_dataset_elements_until_error(&store_data, &store_ts);
                }
            }
        }

        // Phase breakdown. `wait` is round trips + archive think time, `xfer`
        // is bytes on the wire, `parse` is CPU. On a high-latency link `wait`
        // dominating means parallelism will help; `xfer` dominating means the
        // link is already saturated and it will not.
        let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
        debug!(
            "C-GET {sop_uid}: total={total_ms:.0}ms (establish={ms_establish:.0} \
             wait={ms_wait:.0} xfer={ms_transfer:.0} parse={ms_parse:.0}) {bytes} bytes{}",
            if ms_transfer > 0.0 {
                format!(
                    ", {:.2} Mbit/s during transfer",
                    bytes as f64 * 8.0 / 1e6 / (ms_transfer / 1000.0)
                )
            } else {
                String::new()
            },
        );

        result.ok_or_else(|| BackendError("C-GET: no instance received".to_owned()))
    }

    /// Perform a SERIES-level C-GET, receiving all instances in one association.
    /// Calls `on_instance` for each received object as it arrives, enabling
    /// the caller to start decoding in parallel while retrieval is still in progress.
    pub(super) fn do_cget_series(
        &self,
        study_uid: &str,
        series_uid: &str,
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let t_total = std::time::Instant::now();
        let _permit = self.acquire_assoc_permit();
        let t_assoc_start = std::time::Instant::now();

        let mut opts = with_read_timeout(
            base_assoc_opts(&self.config)
                .max_pdu_length(self.config.effective_transfer_pdu_length())
                .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                .with_abstract_syntax(STUDY_ROOT_GET),
            self.config.response_timeout_secs,
        );

        for &sc in STORAGE_CLASSES {
            opts = if RT_IMPLICIT_ONLY.contains(&sc) {
                opts.with_presentation_context(sc, vec![IMPLICIT_VR_LE])
            } else {
                opts.with_abstract_syntax(sc)
            };
        }

        let mut assoc = establish_dimse_assoc_retrying(opts, &self.config, "C-GET series")?;

        debug!(
            "C-GET series-get: association established in {:.0}ms",
            t_assoc_start.elapsed().as_secs_f64() * 1000.0,
        );

        let get_pc = assoc
            .presentation_contexts()
            .iter()
            .find(|pc| pc.id == 1)
            .or_else(|| assoc.presentation_contexts().first())
            .cloned()
            .ok_or_else(|| BackendError("No C-GET presentation context accepted".to_owned()))?;

        // SERIES-level identifier — no SOP Instance UID required.
        let id_obj = InMemDicomObject::from_element_iter([
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, "SERIES"),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study_uid),
            DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series_uid),
        ]);
        let id_bytes = encode_dataset(&id_obj, &get_pc.transfer_syntax)?;

        assoc
            .send(&Pdu::PData {
                data: vec![
                    PDataValue {
                        presentation_context_id: get_pc.id,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: build_cget_rq(STUDY_ROOT_GET, 1),
                    },
                    PDataValue {
                        presentation_context_id: get_pc.id,
                        value_type: PDataValueType::Data,
                        is_last: true,
                        data: id_bytes,
                    },
                ],
            })
            .map_err(|e| BackendError(format!("Send C-GET-RQ (series): {e}")))?;

        let mut instance_count = 0usize;
        let mut t_first: Option<std::time::Duration> = None;

        'recv: loop {
            match assoc
                .receive()
                .map_err(|e| BackendError(format!("Receive: {e}")))?
            {
                Pdu::PData { data } => {
                    let (cmd_pdv, data_pdv) = split_command_data(data);
                    if let Some((cmd_pc_id, cmd_bytes)) = cmd_pdv {
                        let (command_field, status, has_dataset) =
                            parse_command_field_status(&cmd_bytes)?;

                        match command_field {
                            CF_C_STORE_RQ => {
                                let t_sub = std::time::Instant::now();

                                let cmd_obj = decode_implicit_le(&cmd_bytes)?;
                                let store_sop_class =
                                    get_str(&cmd_obj, tags::AFFECTED_SOP_CLASS_UID);
                                let store_sop_instance =
                                    get_str(&cmd_obj, tags::AFFECTED_SOP_INSTANCE_UID);
                                let msg_id = get_u16(&cmd_obj, tags::MESSAGE_ID);

                                let store_data = match data_pdv {
                                    Some((_, d, true)) => d,
                                    Some((_, initial, false)) => {
                                        collect_data_pdus(&mut assoc, initial)?
                                    }
                                    None if has_dataset => {
                                        collect_data_pdus(&mut assoc, Vec::new())?
                                    }
                                    None => Vec::new(),
                                };

                                let store_ts = find_pc_ts(assoc.presentation_contexts(), cmd_pc_id)
                                    .unwrap_or_else(|| IMPLICIT_VR_LE.to_owned());

                                // Acknowledge as soon as the data is in, before parsing:
                                // the response is success either way, so an archive
                                // waiting on it would only be waiting on our CPU.
                                let rsp = build_cstore_rsp(
                                    &store_sop_class,
                                    &store_sop_instance,
                                    msg_id,
                                    2,
                                );
                                let _ = assoc.send(&Pdu::PData {
                                    data: vec![PDataValue {
                                        presentation_context_id: cmd_pc_id,
                                        value_type: PDataValueType::Command,
                                        is_last: true,
                                        data: rsp,
                                    }],
                                });

                                match parse_as_dcm_object(
                                    &store_data,
                                    &store_ts,
                                    &store_sop_class,
                                    &store_sop_instance,
                                ) {
                                    Ok(obj) => {
                                        instance_count += 1;
                                        let elapsed = t_total.elapsed();
                                        if t_first.is_none() {
                                            t_first = Some(elapsed);
                                        }
                                        debug!(
                                            "C-GET series-get: instance {:>3} at {:.0}ms (sub-op {:.0}ms, {} bytes)",
                                            instance_count,
                                            elapsed.as_secs_f64() * 1000.0,
                                            t_sub.elapsed().as_secs_f64() * 1000.0,
                                            store_data.len(),
                                        );
                                        on_instance(obj);
                                    }
                                    Err(e) => warn!("C-GET series parse error: {e}"),
                                }
                            }
                            _cf_c_get_rsp => {
                                match status {
                                    0x0000 => break 'recv, // C-GET complete
                                    0xFF00 => {}           // pending, continue
                                    s => {
                                        if s & 0xF000 != 0 {
                                            error!("C-GET series error status: 0x{s:04X}");
                                            break 'recv; // failure
                                        } else {
                                            warn!("C-GET series warning status: 0x{s:04X}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Pdu::ReleaseRQ => {
                    let _ = assoc.send(&Pdu::ReleaseRP);
                    break 'recv;
                }
                Pdu::ReleaseRP | Pdu::AbortRQ { .. } => break 'recv,
                _ => break 'recv,
            }
        }

        let _ = assoc.release();
        std::thread::yield_now();

        let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
        let first_ms = t_first
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(f64::NAN);
        info!(
            "C-GET series-get DONE: {instance_count} instances, first={first_ms:.0}ms, total={total_ms:.0}ms, avg={:.0}ms/instance",
            if instance_count > 0 {
                total_ms / instance_count as f64
            } else {
                f64::NAN
            },
        );

        Ok(())
    }

    /// Retrieve all instances via parallel IMAGE-level C-GET associations
    /// (up to `retrieve_parallelism()` concurrent). `on_total` reports the
    /// instance count once the C-FIND has resolved it, before the first
    /// instance arrives.
    pub(super) fn do_cget_parallel_instances(
        &self,
        study_uid: &str,
        series_uid: &str,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        let t_total = std::time::Instant::now();

        // C-FIND to discover all instance UIDs first.
        let t_find = std::time::Instant::now();
        let instances = self.query_instances(study_uid, series_uid, "")?;
        debug!(
            "C-GET parallel-get C-FIND: {} instances in {:.0}ms",
            instances.len(),
            t_find.elapsed().as_secs_f64() * 1000.0,
        );

        if instances.is_empty() {
            return Ok(());
        }

        let items: Vec<RetrieveRef> = instances
            .into_iter()
            .map(|inst| {
                RetrieveRef::new(
                    study_uid,
                    series_uid,
                    inst.sop_instance_uid,
                    inst.sop_class_uid,
                )
            })
            .collect();
        on_total(items.len());

        self.do_cget_batch(&items, "parallel-get", &mut |out| match out.object {
            Ok(obj) => on_instance(obj),
            Err(e) => error!("C-GET parallel-get instance error: {e}"),
        })?;

        debug!(
            "C-GET parallel-get: {} instances in {:.0}ms (incl. C-FIND)",
            items.len(),
            t_total.elapsed().as_secs_f64() * 1000.0,
        );
        Ok(())
    }

    /// Retrieve an arbitrary set of instances over a bounded pool of parallel
    /// IMAGE-level C-GET associations (plan-32 §3.4).
    ///
    /// The pool is sized by `retrieve_parallelism()` — `max_associations` under
    /// `ParallelInstanceGet`, 1 under `SeriesGet` — and workers drain a shared
    /// index queue, so a 500-instance batch spawns `parallelism` threads rather
    /// than 500. The association semaphore inside `do_cget` remains the single
    /// authority on concurrent associations; the pool never exceeds it.
    ///
    /// `label` only tags the log lines with the calling path.
    pub(super) fn do_cget_batch(
        &self,
        items: &[RetrieveRef],
        label: &str,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        if items.is_empty() {
            return Ok(());
        }
        let t_total = std::time::Instant::now();
        let total = items.len();
        let workers = self.retrieve_parallelism().clamp(1, total);
        debug!("C-GET {label}: {total} instance(s), {workers} parallel association(s)");

        let mut received = 0usize;
        let mut failed = 0usize;
        let mut t_first: Option<std::time::Duration> = None;

        crate::backend::run_batch(
            items,
            workers,
            |item| {
                self.do_cget(
                    &item.study_uid,
                    &item.series_uid,
                    &item.sop_uid,
                    &item.sop_class_uid,
                )
            },
            &mut |out| {
                let elapsed = t_total.elapsed();
                t_first.get_or_insert(elapsed);
                match &out.object {
                    Ok(_) => received += 1,
                    Err(_) => failed += 1,
                }
                debug!(
                    "C-GET {label}: {:>3}/{total} (idx {}) at {:.0}ms{}",
                    received + failed,
                    out.index,
                    elapsed.as_secs_f64() * 1000.0,
                    if out.object.is_err() { " FAILED" } else { "" },
                );
                on_instance(out);
            },
        );

        let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
        let first_ms = t_first
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(f64::NAN);
        info!(
            "C-GET {label} DONE: {received}/{total} instances ({failed} failed), \
             {workers} parallel, first={first_ms:.0}ms, total={total_ms:.0}ms, avg={:.0}ms/instance",
            if received > 0 {
                total_ms / received as f64
            } else {
                f64::NAN
            },
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::pdu::{
        CF_C_STORE_RSP, NO_DATASET, build_command, build_cstore_rq, encode_u16, encode_ui,
    };
    use super::*;
    use crate::config::DimseConfig;
    use dicom_ul::association::server::ServerAssociationOptions;
    use std::net::TcpListener;

    const CT_IMAGE: &str = "1.2.840.10008.5.1.4.1.1.2";
    const CF_C_GET_RSP: u16 = 0x8010;

    /// What the fake archive sends as the sub-operation's data.
    enum Payload {
        /// Encoded with the transfer syntax negotiated for CT Image Storage.
        Dataset(InMemDicomObject),
        /// Sent as is.
        Raw(Vec<u8>),
    }

    /// What the fake archive observed from the viewer.
    #[derive(Debug, Default)]
    struct ArchiveSaw {
        /// Status of the C-STORE-RSP the viewer sent for the sub-operation.
        store_rsp_status: Option<u16>,
        /// The viewer released the association after the C-GET completed.
        released: bool,
    }

    /// A one-shot C-GET archive on a local port: answers the first C-GET-RQ
    /// with one C-STORE sub-operation, waits for its C-STORE-RSP, completes the
    /// C-GET and answers the release.
    fn fake_archive(
        payload: Payload,
        sop_uid: &'static str,
    ) -> (String, std::thread::JoinHandle<ArchiveSaw>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let archive = std::thread::spawn(move || {
            let mut saw = ArchiveSaw::default();
            let (stream, _) = listener.accept().unwrap();
            let mut opts = ServerAssociationOptions::new()
                .accept_any()
                .promiscuous(true)
                .with_abstract_syntax(STUDY_ROOT_GET);
            for &sc in STORAGE_CLASSES {
                opts = opts.with_abstract_syntax(sc);
            }
            let mut assoc = opts.establish(stream).unwrap();
            let pcs = assoc.presentation_contexts().to_vec();
            let get_pc = pcs
                .iter()
                .find(|pc| pc.abstract_syntax == STUDY_ROOT_GET)
                .expect("C-GET presentation context")
                .id;
            let ct_pc = pcs
                .iter()
                .find(|pc| pc.abstract_syntax == CT_IMAGE)
                .expect("CT storage presentation context")
                .clone();

            let request = assoc.receive().unwrap();
            let Pdu::PData { data } = request else {
                panic!("expected the C-GET-RQ, got {request:?}");
            };
            let (command, _) = split_command_data(data);
            let get_msg_id = get_u16(
                &decode_implicit_le(&command.expect("C-GET-RQ command").1).unwrap(),
                tags::MESSAGE_ID,
            );

            let dataset = match payload {
                Payload::Dataset(obj) => encode_dataset(&obj, &ct_pc.transfer_syntax).unwrap(),
                Payload::Raw(bytes) => bytes,
            };
            assoc
                .send(&Pdu::PData {
                    data: vec![
                        PDataValue {
                            presentation_context_id: ct_pc.id,
                            value_type: PDataValueType::Command,
                            is_last: true,
                            data: build_cstore_rq(CT_IMAGE, sop_uid, 7),
                        },
                        PDataValue {
                            presentation_context_id: ct_pc.id,
                            value_type: PDataValueType::Data,
                            is_last: true,
                            data: dataset,
                        },
                    ],
                })
                .unwrap();

            if let Pdu::PData { data } = assoc.receive().unwrap()
                && let (Some((_, bytes)), _) = split_command_data(data)
            {
                let (field, status, _) = parse_command_field_status(&bytes).unwrap();
                if field == CF_C_STORE_RSP {
                    saw.store_rsp_status = Some(status);
                }
            }

            let get_rsp = build_command(&[
                (
                    tags::AFFECTED_SOP_CLASS_UID,
                    VR::UI,
                    encode_ui(STUDY_ROOT_GET),
                ),
                (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_GET_RSP)),
                (
                    tags::MESSAGE_ID_BEING_RESPONDED_TO,
                    VR::US,
                    encode_u16(get_msg_id),
                ),
                (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(NO_DATASET)),
                (tags::STATUS, VR::US, encode_u16(0x0000)),
            ]);
            assoc
                .send(&Pdu::PData {
                    data: vec![PDataValue {
                        presentation_context_id: get_pc,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: get_rsp,
                    }],
                })
                .unwrap();

            if let Ok(Pdu::ReleaseRQ) = assoc.receive() {
                saw.released = assoc.send(&Pdu::ReleaseRP).is_ok();
            }
            saw
        });
        (addr, archive)
    }

    fn backend_for(address: String) -> DimseBackend {
        DimseBackend::new(DimseConfig {
            address,
            // Bounded, so a broken exchange fails the test instead of hanging it.
            response_timeout_secs: 10,
            ..DimseConfig::default()
        })
    }

    fn ct_dataset(sop_uid: &str) -> InMemDicomObject {
        InMemDicomObject::from_element_iter([
            DataElement::new(tags::SOP_CLASS_UID, VR::UI, CT_IMAGE),
            DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, sop_uid),
            DataElement::new(tags::MODALITY, VR::CS, "CT"),
        ])
    }

    /// The acknowledgement goes out as soon as the data is in; the object is
    /// parsed after the release, and still arrives whole.
    #[test]
    fn a_retrieved_instance_is_acknowledged_released_and_parsed() {
        let (addr, archive) = fake_archive(Payload::Dataset(ct_dataset("1.2.3.4")), "1.2.3.4");
        let obj = backend_for(addr)
            .do_cget("1.2.3", "1.2.3.1", "1.2.3.4", CT_IMAGE)
            .expect("the instance");
        let saw = archive.join().expect("fake archive");

        assert_eq!(saw.store_rsp_status, Some(0x0000), "{saw:?}");
        assert!(saw.released, "{saw:?}");
        let sop = obj
            .element(tags::SOP_INSTANCE_UID)
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(sop.trim_end_matches(['\0', ' ']), "1.2.3.4");
    }

    /// The response never depended on the parse: an instance that does not
    /// parse is still acknowledged and the association still released; only
    /// the retrieval itself fails.
    #[test]
    fn an_unparseable_instance_is_still_acknowledged_and_released() {
        let (addr, archive) = fake_archive(Payload::Raw(vec![0xFF; 64]), "1.2.3.5");
        let got = backend_for(addr).do_cget("1.2.3", "1.2.3.1", "1.2.3.5", CT_IMAGE);
        let saw = archive.join().expect("fake archive");

        assert!(got.is_err());
        assert_eq!(saw.store_rsp_status, Some(0x0000), "{saw:?}");
        assert!(saw.released, "{saw:?}");
    }
}
