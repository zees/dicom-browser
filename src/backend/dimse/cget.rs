//! C-GET SCU implementation (IMAGE-level and SERIES-level).

use super::BackendError;
use super::DimseBackend;
use super::assoc::{base_assoc_opts, establish_dimse_assoc_retrying, with_read_timeout};
use super::attr::{find_pc_ts, get_str, get_u16, log_dataset_elements_until_error};
use super::pdu::decode_implicit_le;
use super::pdu::{
    CF_C_STORE_RQ, IMPLICIT_VR_LE, PdvReader, RT_IMPLICIT_ONLY, STORAGE_CLASSES, STUDY_ROOT_GET,
    build_cget_rq, build_cstore_rsp, collect_data_pdus, dimse_failure, encode_dataset,
    parse_as_dcm_object, parse_command_field_status, parse_dataset_until, split_command_data,
};
use crate::backend::InstanceTransfer;
use crate::dicomhelper::raw_bytes::part10_with_meta;
use dicom_core::{DataElement, VR};
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use dicom_ul::ClientAssociationOptions;
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use log::{debug, error, info, warn};
use std::time::Duration;

/// Elements that open the bulk of an object — megabytes a header-only read
/// would rather abort the association than receive: Pixel Data (an RT Dose
/// grid) and ROI Contour Sequence (a structure set's contours).
const BULK_PAYLOAD_STARTS: [dicom_core::Tag; 2] = [tags::PIXEL_DATA, tags::ROI_CONTOUR_SEQUENCE];

impl DimseBackend {
    /// Perform a C-GET to retrieve one SOP instance. Returns an in-memory DICOM object.
    ///
    /// With a `stop_tag` the sub-operation's dataset is parsed as it arrives,
    /// up to that tag, and the rest is not parsed. When the stop tag opens one
    /// of the [`BULK_PAYLOAD_STARTS`] and that payload is still on the wire,
    /// the association is aborted instead of letting it arrive: a C-STORE
    /// cannot be stopped any other way, and only a payload that large is worth
    /// the archive logging an aborted retrieval. Any other stop reads the
    /// remainder to the end and completes normally. `transfer` is
    /// fed the bytes of a stop-tag read, and aborts it when asked.
    pub(super) fn do_cget(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
        sop_class_uid: &str,
        stop_tag: Option<dicom_core::Tag>,
        transfer: Option<&InstanceTransfer>,
    ) -> Result<DefaultDicomObject, BackendError> {
        self.do_cget_with(
            study_uid,
            series_uid,
            sop_uid,
            sop_class_uid,
            stop_tag,
            transfer,
            false,
        )
        .map(|(obj, _)| obj)
    }

    /// [`do_cget`](Self::do_cget), keeping the received data set behind a
    /// locally built file meta group when `keep_bytes` (plan-74). Only a full,
    /// unmetered read keeps them: a streamed read never holds the whole data
    /// set.
    #[allow(clippy::too_many_arguments)]
    #[tracing::instrument(
        name = "dimse.op",
        skip_all,
        fields(op = "C-GET", level = "IMAGE", sop_class = sop_class_uid)
    )]
    pub(super) fn do_cget_with(
        &self,
        study_uid: &str,
        series_uid: &str,
        sop_uid: &str,
        sop_class_uid: &str,
        stop_tag: Option<dicom_core::Tag>,
        transfer: Option<&InstanceTransfer>,
        keep_bytes: bool,
    ) -> Result<(DefaultDicomObject, Option<bytes::Bytes>), BackendError> {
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
            opts = with_store_sub_op_context(opts, sc);
        }
        if !STORAGE_CLASSES.contains(&sop_class_uid) {
            opts = with_store_sub_op_context(opts, sop_class_uid);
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

        // The archive can send the instance only under a storage context it
        // accepted for its class. One it rejected (an acceptor that does not
        // support the class) dooms the retrieval, and the archive's answer
        // rarely says why — so note it, to explain the failure below.
        let class_refused = !sop_class_uid.is_empty()
            && !assoc
                .presentation_contexts()
                .iter()
                .any(|pc| pc.abstract_syntax.trim_end_matches('\0') == sop_class_uid);
        if class_refused {
            warn!(
                "C-GET: the archive rejected the storage presentation context for \
                 {sop_class_uid}; it cannot send sop_instance={sop_uid}"
            );
        }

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
        // The first instance, when a stop-tag read already parsed it.
        let mut parsed_early: Option<Result<DefaultDicomObject, BackendError>> = None;
        // The archive's failure response, when it refused the retrieval.
        let mut failure: Option<BackendError> = None;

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

                                // Streamed when bounded by a stop tag, or when a
                                // meter wants the bytes as they arrive.
                                if (stop_tag.is_some() || transfer.is_some())
                                    && received.is_none()
                                    && parsed_early.is_none()
                                    && (data_pdv.is_some() || has_dataset)
                                {
                                    let store_ts =
                                        find_pc_ts(assoc.presentation_contexts(), cmd_pc_id)
                                            .unwrap_or_else(|| IMPLICIT_VR_LE.to_owned());
                                    let (initial, last) = data_pdv
                                        .map_or((Vec::new(), false), |(_, d, last)| (d, last));
                                    let (parsed, cut, drained) = {
                                        let mut reader =
                                            PdvReader::new(&mut assoc, initial, last, transfer);
                                        let parsed = parse_dataset_until(
                                            &mut reader,
                                            &store_ts,
                                            &store_sop_class,
                                            &store_sop_instance,
                                            stop_tag,
                                        );
                                        // Only a bulk payload still on the wire is worth an abort.
                                        let cut = parsed.is_ok()
                                            && stop_tag.is_some_and(|stop| {
                                                BULK_PAYLOAD_STARTS.contains(&stop)
                                            })
                                            && !reader.all_received();
                                        // A transfer stopped by its meter is not read on.
                                        let stopped = parsed.is_err()
                                            && transfer.is_some_and(InstanceTransfer::should_abort);
                                        let drained = if cut || stopped {
                                            Ok(())
                                        } else {
                                            reader.drain()
                                        };
                                        (parsed, cut || stopped || drained.is_err(), drained)
                                    };
                                    ms_transfer += t_sub.elapsed().as_secs_f64() * 1000.0;
                                    if cut {
                                        // The rest goes with the association.
                                        let _ = assoc.abort();
                                        std::thread::yield_now();
                                        drop(permit);
                                        if let Err(e) = drained {
                                            return Err(BackendError(format!("C-GET: {e}")));
                                        }
                                        if parsed.is_ok() {
                                            debug!(
                                                "C-GET: sop_instance={store_sop_instance} read up to {stop_tag:?} \
                                                 in {:.0}ms; association aborted to skip the rest",
                                                t_total.elapsed().as_secs_f64() * 1000.0
                                            );
                                        }
                                        return parsed.map(|obj| (obj, None));
                                    }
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
                                    parsed_early = Some(parsed);
                                    continue 'recv;
                                }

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
                                            let err = dimse_failure("C-GET", s, &cmd_bytes);
                                            error!("{err} (sop_instance={sop_uid})");
                                            failure = Some(err);
                                            break 'recv;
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
        let mut kept: Option<bytes::Bytes> = None;
        if let Some(parsed) = parsed_early {
            match parsed {
                Ok(obj) => result = Some(obj),
                Err(e) => warn!("C-GET parse error (read up to the stop tag): {e}"),
            }
        } else if let Some((store_data, store_ts, store_sop_class, store_sop_instance)) = received {
            let t_parse = std::time::Instant::now();
            let parsed = parse_as_dcm_object(
                &store_data,
                &store_ts,
                &store_sop_class,
                &store_sop_instance,
            );
            ms_parse += t_parse.elapsed().as_secs_f64() * 1000.0;
            match parsed {
                Ok(obj) => {
                    if keep_bytes {
                        match part10_with_meta(obj.meta(), &store_data) {
                            Ok(file) => kept = Some(bytes::Bytes::from(file)),
                            Err(e) => warn!("C-GET: received bytes not kept: {e}"),
                        }
                    }
                    result = Some(obj);
                }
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

        // A refusal says why; only a silent completion is "nothing received".
        result.map(|obj| (obj, kept)).ok_or_else(|| {
            let err =
                failure.unwrap_or_else(|| BackendError("C-GET: no instance received".to_owned()));
            if class_refused {
                BackendError(format!(
                    "{}. The archive did not accept a storage presentation context for \
                     this instance's SOP class, {}, so it cannot send it by C-GET \
                     (try C-MOVE, or enable the class on the archive).",
                    err.0,
                    sop_class_label(sop_class_uid)
                ))
            } else {
                err
            }
        })
    }

    /// Perform a SERIES-level C-GET, receiving all instances in one association.
    /// Calls `on_instance` for each received object as it arrives, enabling
    /// the caller to start decoding in parallel while retrieval is still in progress.
    #[tracing::instrument(name = "dimse.op", skip_all, fields(op = "C-GET", level = "SERIES"))]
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
            opts = with_store_sub_op_context(opts, sc);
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
        let mut failure: Option<BackendError> = None;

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
                                            let err = dimse_failure("C-GET series", s, &cmd_bytes);
                                            error!("{err} (series={series_uid})");
                                            failure = Some(err);
                                            break 'recv;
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

        // A refusal must not pass for an empty series; the caller keeps any
        // instances that did arrive and reports the rest as missing.
        failure.map_or(Ok(()), Err)
    }
}

/// `Name (uid)` for a standard SOP class, the bare UID otherwise.
fn sop_class_label(uid: &str) -> String {
    use dicom_core::dictionary::UidDictionary as _;
    match dicom_dictionary_std::StandardSopClassDictionary.by_uid(uid) {
        Some(entry) => format!("{} ({uid})", entry.name),
        None => uid.to_owned(),
    }
}

/// Propose `sop_class` for the C-STORE sub-operations of a C-GET, with an
/// SCP/SCU Role Selection item claiming the SCP role (PS3.7 D.3.3.4).
///
/// On a C-GET association the requestor receives the instances, so it acts as
/// Storage SCP. Without the role item the default applies — requestor is SCU
/// only — and a strict archive (e.g. dcmqrscp) refuses the sub-operations.
/// The SCU role is not claimed: nothing is ever stored *to* the peer here.
fn with_store_sub_op_context<'a>(
    opts: ClientAssociationOptions<'a>,
    sop_class: &'a str,
) -> ClientAssociationOptions<'a> {
    let opts = if RT_IMPLICIT_ONLY.contains(&sop_class) {
        opts.with_presentation_context(sop_class, vec![IMPLICIT_VR_LE])
    } else {
        opts.with_abstract_syntax(sop_class)
    };
    opts.with_role_selection(sop_class, false, true)
}

#[cfg(test)]
mod tests {
    use super::super::pdu::{
        CF_C_STORE_RSP, NO_DATASET, build_command, build_cstore_rq, encode_u16, encode_ui,
    };
    use super::*;
    use crate::config::DimseConfig;
    use dicom_ul::association::Association;
    use dicom_ul::association::server::{Negotiation, ServerAssociationOptions};
    use dicom_ul::pdu::RequestorRoles;
    use std::net::TcpListener;

    const CT_IMAGE: &str = "1.2.840.10008.5.1.4.1.1.2";
    /// Data bytes per P-DATA the fake archive sends.
    const FRAGMENT: usize = 16 * 1024;
    const GRID_BYTES: usize = 2 * 1024 * 1024;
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
        /// The sub-operation's data set as sent, and its transfer syntax.
        sent: Vec<u8>,
        sent_ts: String,
        /// Status of the C-STORE-RSP the viewer sent for the sub-operation.
        store_rsp_status: Option<u16>,
        /// The viewer released the association after the C-GET completed.
        released: bool,
        /// Roles the viewer asked for on CT Image Storage (the archive
        /// grants whatever is proposed, so this is the request).
        ct_roles: Option<RequestorRoles>,
        /// The viewer aborted the association (or hung up) mid-exchange.
        aborted: bool,
    }

    /// Grants every proposed role, so the negotiated roles show what the
    /// requestor asked for.
    struct GrantRoles;

    impl Negotiation for GrantRoles {
        fn negotiate_roles(&self, _: &str, scu: bool, scp: bool) -> Option<RequestorRoles> {
            Some(RequestorRoles { scu, scp })
        }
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
            let mut assoc = opts.with_negotiation(GrantRoles).establish(stream).unwrap();
            saw.ct_roles = Some(assoc.requestor_roles_for(CT_IMAGE));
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
            saw.sent = dataset.clone();
            saw.sent_ts = ct_pc.transfer_syntax.clone();
            // The data goes out in fragments, as a real archive's large
            // dataset would, so a reader can stop part-way through.
            let fragments: Vec<&[u8]> = dataset.chunks(FRAGMENT).collect();
            let count = fragments.len().max(1);
            for i in 0..count {
                let mut data = Vec::new();
                if i == 0 {
                    data.push(PDataValue {
                        presentation_context_id: ct_pc.id,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: build_cstore_rq(CT_IMAGE, sop_uid, 7),
                    });
                }
                data.push(PDataValue {
                    presentation_context_id: ct_pc.id,
                    value_type: PDataValueType::Data,
                    is_last: i + 1 == count,
                    data: fragments.get(i).map_or_else(Vec::new, |f| f.to_vec()),
                });
                if assoc.send(&Pdu::PData { data }).is_err() {
                    saw.aborted = true;
                    return saw;
                }
            }

            match assoc.receive() {
                Ok(Pdu::PData { data }) => {
                    if let (Some((_, bytes)), _) = split_command_data(data) {
                        let (field, status, _) = parse_command_field_status(&bytes).unwrap();
                        if field == CF_C_STORE_RSP {
                            saw.store_rsp_status = Some(status);
                        }
                    }
                }
                Ok(Pdu::AbortRQ { .. }) | Err(_) => {
                    saw.aborted = true;
                    return saw;
                }
                Ok(other) => panic!("unexpected PDU after the sub-operation: {other:?}"),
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

    /// An archive that answers the C-GET-RQ with a failure status and an
    /// Error Comment, sending no sub-operation. Unless `promiscuous`, it
    /// rejects storage contexts for classes outside [`STORAGE_CLASSES`].
    fn refusing_archive(status: u16, comment: &'static str, promiscuous: bool) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut opts = ServerAssociationOptions::new()
                .accept_any()
                .promiscuous(promiscuous)
                .with_abstract_syntax(STUDY_ROOT_GET);
            for &sc in STORAGE_CLASSES {
                opts = opts.with_abstract_syntax(sc);
            }
            let mut assoc = opts.establish(stream).unwrap();
            let get_pc = assoc
                .presentation_contexts()
                .iter()
                .find(|pc| pc.abstract_syntax == STUDY_ROOT_GET)
                .expect("C-GET presentation context")
                .id;
            let _request = assoc.receive().unwrap();
            let rsp = build_command(&[
                (
                    tags::AFFECTED_SOP_CLASS_UID,
                    VR::UI,
                    encode_ui(STUDY_ROOT_GET),
                ),
                (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_GET_RSP)),
                (tags::MESSAGE_ID_BEING_RESPONDED_TO, VR::US, encode_u16(1)),
                (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(NO_DATASET)),
                (tags::STATUS, VR::US, encode_u16(status)),
                (tags::ERROR_COMMENT, VR::LO, comment.as_bytes().to_vec()),
            ]);
            let _ = assoc.send(&Pdu::PData {
                data: vec![PDataValue {
                    presentation_context_id: get_pc,
                    value_type: PDataValueType::Command,
                    is_last: true,
                    data: rsp,
                }],
            });
            if let Ok(Pdu::ReleaseRQ) = assoc.receive() {
                let _ = assoc.send(&Pdu::ReleaseRP);
            }
        });
        addr
    }

    /// A refused retrieval fails with the archive's reason, not as an
    /// instance that silently never came.
    #[test]
    fn a_refused_instance_get_carries_the_archive_reason() {
        let addr = refusing_archive(0xC000, "File not found on storage", true);
        let err = backend_for(addr)
            .do_cget("1.2.3", "1.2.3.1", "1.2.3.4", CT_IMAGE, None, None)
            .expect_err("refused");
        assert!(err.0.contains("0xC000 (unable to process)"), "{err}");
        assert!(err.0.contains("File not found on storage"), "{err}");
        assert!(!err.0.contains("did not accept"), "{err}");
    }

    /// An archive that rejects the instance's storage context cannot send it;
    /// the error names the class, since the archive's own answer rarely does.
    #[test]
    fn a_rejected_storage_context_is_named_in_the_error() {
        const VL_PHOTO: &str = "1.2.840.10008.5.1.4.1.1.77.1.4";
        assert!(!STORAGE_CLASSES.contains(&VL_PHOTO));
        let addr = refusing_archive(0xC000, "", false);
        let err = backend_for(addr)
            .do_cget("1.2.3", "1.2.3.1", "1.2.3.4", VL_PHOTO, None, None)
            .expect_err("refused");
        assert!(err.0.contains("did not accept"), "{err}");
        assert!(err.0.contains("VL Photographic Image Storage"), "{err}");
    }

    /// The multi-frame Secondary Capture classes ride along on every C-GET,
    /// so a SERIES-level retrieval can receive them.
    #[test]
    fn multi_frame_secondary_capture_is_proposed() {
        for uid in [
            "1.2.840.10008.5.1.4.1.1.7.1",
            "1.2.840.10008.5.1.4.1.1.7.2",
            "1.2.840.10008.5.1.4.1.1.7.3",
            "1.2.840.10008.5.1.4.1.1.7.4",
        ] {
            assert!(STORAGE_CLASSES.contains(&uid), "{uid}");
        }
    }

    /// The same at SERIES level: a refusal is an error, not an empty series.
    #[test]
    fn a_refused_series_get_is_an_error() {
        let addr = refusing_archive(0xA702, "Out of space", true);
        let mut received = 0;
        let err = backend_for(addr)
            .do_cget_series("1.2.3", "1.2.3.1", &mut |_| received += 1)
            .expect_err("refused");
        assert_eq!(received, 0);
        assert!(err.0.contains("0xA702 (out of resources)"), "{err}");
        assert!(err.0.contains("Out of space"), "{err}");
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
            .do_cget("1.2.3", "1.2.3.1", "1.2.3.4", CT_IMAGE, None, None)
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

    /// The bytes kept for the hex view are the data set exactly as it came off
    /// the wire, behind a locally built file meta group (plan-74).
    #[test]
    fn a_full_read_keeps_the_data_set_as_received() {
        use crate::backend::DicomBackend;
        let (addr, archive) = fake_archive(Payload::Dataset(ct_dataset("1.2.3.8")), "1.2.3.8");
        let (obj, raw) = backend_for(addr)
            .get_instance_object_raw("1.2.3", "1.2.3.1", "1.2.3.8", CT_IMAGE)
            .expect("the instance");
        let saw = archive.join().expect("fake archive");
        assert_eq!(sop_of(&obj), "1.2.3.8");

        let raw = raw.expect("bytes kept").into_kept();
        assert_eq!(
            raw.origin,
            crate::dicomhelper::raw_bytes::RawOrigin::Received {
                via: crate::dicomhelper::raw_bytes::Transport::DimseCGet
            }
        );
        let layout = raw.layout.clone().unwrap();
        assert!(layout.error.is_none(), "{:?}", layout.error);
        let len = raw.bytes.len();
        assert_eq!(
            raw.bytes.slice(layout.dataset_offset..len),
            Some(&saw.sent[..])
        );
        assert_eq!(raw.bytes.slice(128..132), Some(&b"DICM"[..]));
        assert_eq!(
            raw.transfer_syntax.trim_end_matches('\0'),
            saw.sent_ts.trim_end_matches('\0')
        );
    }

    /// A header-only read never keeps bytes: it never holds the whole data
    /// set.
    #[test]
    fn a_stop_tag_read_keeps_no_bytes() {
        let (addr, archive) = fake_archive(Payload::Dataset(ct_dataset("1.2.3.9")), "1.2.3.9");
        let (_, kept) = backend_for(addr)
            .do_cget_with(
                "1.2.3",
                "1.2.3.1",
                "1.2.3.9",
                CT_IMAGE,
                Some(tags::PATIENT_ID),
                None,
                true,
            )
            .expect("the header");
        archive.join().expect("fake archive");
        assert!(kept.is_none());
    }

    /// The response never depended on the parse: an instance that does not
    /// parse is still acknowledged and the association still released; only
    /// the retrieval itself fails.
    #[test]
    fn an_unparseable_instance_is_still_acknowledged_and_released() {
        let (addr, archive) = fake_archive(Payload::Raw(vec![0xFF; 64]), "1.2.3.5");
        let got = backend_for(addr).do_cget("1.2.3", "1.2.3.1", "1.2.3.5", CT_IMAGE, None, None);
        let saw = archive.join().expect("fake archive");

        assert!(got.is_err());
        assert_eq!(saw.store_rsp_status, Some(0x0000), "{saw:?}");
        assert!(saw.released, "{saw:?}");
    }

    /// The requestor receives the sub-operations, so it must claim the Storage
    /// SCP role for them (PS3.7 D.3.3.4) — and only that role.
    #[test]
    fn storage_contexts_claim_the_scp_role() {
        let (addr, archive) = fake_archive(Payload::Dataset(ct_dataset("1.2.3.6")), "1.2.3.6");
        backend_for(addr)
            .do_cget("1.2.3", "1.2.3.1", "1.2.3.6", CT_IMAGE, None, None)
            .expect("the instance");
        let saw = archive.join().expect("fake archive");

        assert_eq!(
            saw.ct_roles,
            Some(RequestorRoles {
                scu: false,
                scp: true
            }),
            "{saw:?}"
        );
    }

    /// A CT dataset with a large grid behind its header.
    fn with_grid(sop_uid: &str) -> InMemDicomObject {
        let mut obj = ct_dataset(sop_uid);
        obj.put(DataElement::new(
            tags::PIXEL_DATA,
            VR::OB,
            dicom_core::PrimitiveValue::from(vec![3u8; GRID_BYTES]),
        ));
        obj
    }

    fn sop_of(obj: &DefaultDicomObject) -> String {
        let sop = obj
            .element(tags::SOP_INSTANCE_UID)
            .unwrap()
            .to_str()
            .unwrap();
        sop.trim_end_matches(['\0', ' ']).to_owned()
    }

    /// Read up to Pixel Data: the header comes back and the grid is skipped by
    /// aborting the association — the viewer pulls a few fragments, not 2 MB.
    #[test]
    fn a_read_up_to_pixel_data_aborts_instead_of_taking_the_grid() {
        let (addr, archive) = fake_archive(Payload::Dataset(with_grid("1.2.3.7")), "1.2.3.7");
        let meter = crate::backend::TransferMeter::new(1, |_| {});
        let transfer = meter.start();
        let obj = backend_for(addr)
            .do_cget(
                "1.2.3",
                "1.2.3.1",
                "1.2.3.7",
                CT_IMAGE,
                Some(tags::PIXEL_DATA),
                Some(&transfer),
            )
            .expect("the header");
        let saw = archive.join().expect("fake archive");

        assert_eq!(sop_of(&obj), "1.2.3.7");
        assert!(obj.element_opt(tags::PIXEL_DATA).unwrap().is_none());
        assert!(saw.aborted, "{saw:?}");
        assert_eq!(saw.store_rsp_status, None, "{saw:?}");
        drop(transfer);
        let read = meter.snapshot().bytes;
        assert!(
            read < 256 * 1024,
            "read {read} bytes of a {GRID_BYTES}-byte grid"
        );
    }

    /// A structure set read up to its contours: the ROI Contour Sequence is
    /// skipped the same way as a dose grid.
    #[test]
    fn a_read_up_to_the_contours_aborts_instead_of_taking_them() {
        let mut obj = ct_dataset("1.2.3.11");
        let item = InMemDicomObject::from_element_iter([DataElement::new(
            tags::CONTOUR_DATA,
            VR::OB,
            dicom_core::PrimitiveValue::from(vec![1u8; GRID_BYTES]),
        )]);
        obj.put(DataElement::new(
            tags::ROI_CONTOUR_SEQUENCE,
            VR::SQ,
            dicom_core::value::DataSetSequence::from(vec![item]),
        ));
        let (addr, archive) = fake_archive(Payload::Dataset(obj), "1.2.3.11");
        let meter = crate::backend::TransferMeter::new(1, |_| {});
        let transfer = meter.start();
        let got = backend_for(addr)
            .do_cget(
                "1.2.3",
                "1.2.3.1",
                "1.2.3.11",
                CT_IMAGE,
                Some(tags::ROI_CONTOUR_SEQUENCE),
                Some(&transfer),
            )
            .expect("the header");
        let saw = archive.join().expect("fake archive");

        assert_eq!(sop_of(&got), "1.2.3.11");
        assert!(
            got.element_opt(tags::ROI_CONTOUR_SEQUENCE)
                .unwrap()
                .is_none()
        );
        assert!(saw.aborted, "{saw:?}");
        drop(transfer);
        let read = meter.snapshot().bytes;
        assert!(
            read < 256 * 1024,
            "read {read} bytes of {GRID_BYTES} bytes of contours"
        );
    }

    /// A stop anywhere but a bulk payload leaves little behind: the rest is read,
    /// the sub-operation acknowledged and the association released — no abort.
    #[test]
    fn an_early_stop_elsewhere_completes_normally() {
        let (addr, archive) = fake_archive(Payload::Dataset(with_grid("1.2.3.8")), "1.2.3.8");
        let obj = backend_for(addr)
            .do_cget(
                "1.2.3",
                "1.2.3.1",
                "1.2.3.8",
                CT_IMAGE,
                Some(tags::MODALITY),
                None,
            )
            .expect("the instance");
        let saw = archive.join().expect("fake archive");

        assert_eq!(sop_of(&obj), "1.2.3.8");
        assert!(obj.element_opt(tags::MODALITY).unwrap().is_none());
        assert!(!saw.aborted, "{saw:?}");
        assert_eq!(saw.store_rsp_status, Some(0x0000), "{saw:?}");
        assert!(saw.released, "{saw:?}");
    }

    /// A stop tag past the end parses the whole object off the wire.
    #[test]
    fn a_stop_past_the_end_reads_everything() {
        let (addr, archive) = fake_archive(Payload::Dataset(with_grid("1.2.3.9")), "1.2.3.9");
        let obj = backend_for(addr)
            .do_cget(
                "1.2.3",
                "1.2.3.1",
                "1.2.3.9",
                CT_IMAGE,
                Some(dicom_core::Tag(0x7FE0, 0x0011)),
                None,
            )
            .expect("the instance");
        let saw = archive.join().expect("fake archive");

        let grid = obj.element(tags::PIXEL_DATA).unwrap().to_bytes().unwrap();
        assert_eq!(grid.len(), GRID_BYTES);
        assert!(!saw.aborted, "{saw:?}");
        assert!(saw.released, "{saw:?}");
    }

    /// A metered read without a stop tag (a viewer loading an RT object) is
    /// parsed whole as it arrives, reports every byte, and completes normally.
    #[test]
    fn a_metered_full_read_reports_its_bytes() {
        let (addr, archive) = fake_archive(Payload::Dataset(with_grid("1.2.3.12")), "1.2.3.12");
        let meter = crate::backend::TransferMeter::new(1, |_| {});
        let transfer = meter.start();
        let obj = backend_for(addr)
            .do_cget(
                "1.2.3",
                "1.2.3.1",
                "1.2.3.12",
                CT_IMAGE,
                None,
                Some(&transfer),
            )
            .expect("the instance");
        let saw = archive.join().expect("fake archive");

        let grid = obj.element(tags::PIXEL_DATA).unwrap().to_bytes().unwrap();
        assert_eq!(grid.len(), GRID_BYTES);
        assert!(meter.snapshot().bytes as usize > GRID_BYTES);
        assert!(!saw.aborted, "{saw:?}");
        assert!(saw.released, "{saw:?}");
    }

    /// A background transfer stopped by its meter aborts the association and
    /// fails the retrieval.
    #[test]
    fn a_metered_abort_stops_the_transfer() {
        let (addr, archive) = fake_archive(Payload::Dataset(with_grid("1.2.3.10")), "1.2.3.10");
        let meter = crate::backend::TransferMeter::new(1, |_| {}).with_abort(|| true);
        let transfer = meter.start();
        let got = backend_for(addr).do_cget(
            "1.2.3",
            "1.2.3.1",
            "1.2.3.10",
            CT_IMAGE,
            Some(dicom_core::Tag(0x7FE0, 0x0011)),
            Some(&transfer),
        );
        let saw = archive.join().expect("fake archive");

        let err = got.expect_err("aborted");
        assert!(err.0.contains(crate::backend::TRANSFER_ABORTED), "{err}");
        assert!(saw.aborted, "{saw:?}");
    }
}
