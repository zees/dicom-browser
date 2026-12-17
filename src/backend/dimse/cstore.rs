//! C-STORE SCU implementation.

use super::BackendError;
use super::DimseBackend;
use super::assoc::{EstablishClass, base_assoc_opts, establish_dimse_assoc_for, with_read_timeout};
use super::attr::get_u16;
use super::pdu::{build_cstore_rq, decode_implicit_le, split_command_data};
use crate::backend::{StoreItem, StoreOutcome, StoreShardError};
use dicom_dictionary_std::tags;
use dicom_encoding::TransferSyntaxIndex;
use dicom_object::DefaultDicomObject;
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use log::{debug, error, info, warn};
use std::time::Duration;

/// Everything a shard's C-STOREs need from the accepted presentation context.
struct NegotiatedPc {
    id: u8,
    /// The abstract syntax we proposed and the peer accepted; every instance's
    /// Affected SOP Class UID must equal it.
    abstract_syntax: String,
    transfer_syntax: String,
    /// Max PDV payload per P-DATA, derived from the acceptor's max PDU length.
    chunk_size: usize,
}

impl DimseBackend {
    #[allow(dead_code)]
    #[tracing::instrument(name = "dimse.op", skip_all, fields(op = "C-STORE"))]
    pub(super) fn do_cstore(&self, file_path: &std::path::Path) -> Result<(), BackendError> {
        use dicom_object::open_file as dicom_open_file;

        let _permit = self.acquire_assoc_permit();
        let obj = dicom_open_file(file_path)
            .map_err(|e| BackendError(format!("C-STORE: parse DICOM file: {e}")))?;
        let meta = obj.meta();
        let sop_class_uid = meta.media_storage_sop_class_uid().trim().to_owned();
        let sop_instance_uid = meta.media_storage_sop_instance_uid().trim().to_owned();
        let file_ts_uid = meta.transfer_syntax().trim().to_owned();

        info!(
            "C-STORE start: sop_instance={sop_instance_uid} sop_class={sop_class_uid} \
             file_ts={file_ts_uid} addr={}",
            self.config.address
        );

        let mut assoc = establish_dimse_assoc_for(
            with_read_timeout(
                base_assoc_opts(&self.config)
                    .max_pdu_length(self.config.max_pdu_length)
                    .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                    .with_presentation_context(&sop_class_uid, vec![&file_ts_uid]),
                self.config.response_timeout_secs,
            ),
            &self.config,
            "C-STORE",
            Some(sop_class_uid.as_str()),
        )?;

        let pc = assoc
            .presentation_contexts()
            .first()
            .cloned()
            .ok_or_else(|| BackendError("C-STORE: no accepted presentation context".to_owned()))?;

        // Re-encode the dataset in the negotiated transfer syntax.
        let accepted_ts_uid = pc.transfer_syntax.trim().to_owned();
        debug!(
            "C-STORE association established: accepted_ts={accepted_ts_uid} pc_id={}",
            pc.id
        );
        let ts = TransferSyntaxRegistry
            .get(&accepted_ts_uid)
            .ok_or_else(|| {
                BackendError(format!(
                    "C-STORE: unknown transfer syntax {accepted_ts_uid}"
                ))
            })?;
        let mut dataset_buf: Vec<u8> = Vec::new();
        obj.write_dataset_with_ts(&mut dataset_buf, ts)
            .map_err(|e| BackendError(format!("C-STORE: re-encode dataset: {e}")))?;

        let msg_id = 1u16;
        // Chunk by the peer's negotiated max PDU length (minus PDV overhead),
        // not our own config value — the two sides need not match.
        let chunk_size = (assoc.acceptor_max_pdu_length() as usize)
            .saturating_sub(6)
            .max(512);
        debug!(
            "C-STORE dataset encoded: {} bytes, chunk_size={chunk_size}",
            dataset_buf.len()
        );
        let cmd = build_cstore_rq(&sop_class_uid, &sop_instance_uid, msg_id);
        assoc
            .send(&Pdu::PData {
                data: vec![PDataValue {
                    presentation_context_id: pc.id,
                    value_type: PDataValueType::Command,
                    is_last: true,
                    data: cmd,
                }],
            })
            .map_err(|e| BackendError(format!("C-STORE: send command: {e}")))?;

        send_dataset_chunks(
            &mut assoc,
            pc.id,
            &dataset_buf,
            chunk_size,
            &sop_instance_uid,
            &self.config.address,
        )?;

        if let Some(msg) = receive_cstore_rsp(&mut assoc, &sop_instance_uid)? {
            return Err(BackendError(msg));
        }

        info!("C-STORE complete: sop_instance={sop_instance_uid}");
        // Graceful teardown: A-RELEASE-RQ / A-RELEASE-RP, not A-ABORT. Aborting
        // after a successful C-STORE-RSP is protocol-unclean and makes the SCP
        // log a spurious "association aborted by peer" WARN per instance.
        if let Err(e) = assoc.release() {
            debug!("C-STORE release failed (data already stored): {e}");
        }
        Ok(())
    }

    /// C-STORE SCU: send an in-memory DICOM object to the remote SCP (no disk I/O).
    #[tracing::instrument(name = "dimse.op", skip_all, fields(op = "C-STORE"))]
    pub(super) fn do_cstore_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        let _permit = self.acquire_assoc_permit();
        let meta = obj.meta();
        let sop_class_uid = meta.media_storage_sop_class_uid().trim().to_owned();
        let sop_instance_uid = meta.media_storage_sop_instance_uid().trim().to_owned();
        let file_ts_uid = meta.transfer_syntax().trim().to_owned();

        info!(
            "C-STORE (object) start: sop_instance={sop_instance_uid} sop_class={sop_class_uid} \
             file_ts={file_ts_uid} addr={}",
            self.config.address
        );

        let mut assoc = establish_dimse_assoc_for(
            with_read_timeout(
                base_assoc_opts(&self.config)
                    .max_pdu_length(self.config.max_pdu_length)
                    .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                    .with_presentation_context(&sop_class_uid, vec![&file_ts_uid]),
                self.config.response_timeout_secs,
            ),
            &self.config,
            "C-STORE",
            Some(sop_class_uid.as_str()),
        )?;

        let pc = assoc
            .presentation_contexts()
            .first()
            .cloned()
            .ok_or_else(|| BackendError("C-STORE: no accepted presentation context".to_owned()))?;

        let accepted_ts_uid = pc.transfer_syntax.trim().to_owned();
        debug!(
            "C-STORE (object) association established: accepted_ts={accepted_ts_uid} pc_id={}",
            pc.id
        );
        let ts = TransferSyntaxRegistry
            .get(&accepted_ts_uid)
            .ok_or_else(|| {
                BackendError(format!(
                    "C-STORE: unknown transfer syntax {accepted_ts_uid}"
                ))
            })?;
        let mut dataset_buf: Vec<u8> = Vec::new();
        obj.write_dataset_with_ts(&mut dataset_buf, ts)
            .map_err(|e| BackendError(format!("C-STORE: re-encode dataset: {e}")))?;

        let msg_id = 1u16;
        // Chunk by the peer's negotiated max PDU length (minus PDV overhead),
        // not our own config value — the two sides need not match.
        let chunk_size = (assoc.acceptor_max_pdu_length() as usize)
            .saturating_sub(6)
            .max(512);
        debug!(
            "C-STORE (object) dataset encoded: {} bytes, chunk_size={chunk_size}",
            dataset_buf.len()
        );
        let cmd = build_cstore_rq(&sop_class_uid, &sop_instance_uid, msg_id);
        assoc
            .send(&Pdu::PData {
                data: vec![PDataValue {
                    presentation_context_id: pc.id,
                    value_type: PDataValueType::Command,
                    is_last: true,
                    data: cmd,
                }],
            })
            .map_err(|e| BackendError(format!("C-STORE: send command: {e}")))?;

        send_dataset_chunks(
            &mut assoc,
            pc.id,
            &dataset_buf,
            chunk_size,
            &sop_instance_uid,
            &self.config.address,
        )?;

        if let Some(msg) = receive_cstore_rsp(&mut assoc, &sop_instance_uid)? {
            return Err(BackendError(msg));
        }

        info!("C-STORE (object) complete: sop_instance={sop_instance_uid}");
        // Graceful teardown: A-RELEASE-RQ / A-RELEASE-RP, not A-ABORT. Aborting
        // after a successful C-STORE-RSP is protocol-unclean and makes the SCP
        // log a spurious "association aborted by peer" WARN per instance.
        if let Err(e) = assoc.release() {
            debug!("C-STORE (object) release failed (data already stored): {e}");
        }
        Ok(())
    }

    /// Batched C-STORE SCU: send many instances of one SOP class over a single
    /// association (one presentation context, incrementing MessageID), reporting
    /// a [`StoreOutcome`] per instance. Ported from the DICOM Gateway's
    /// `execute_cstore` loop (plan-10 §4.4).
    ///
    /// A transient establish rejection (A-ASSOCIATE-RJ rejected-transient, TCP
    /// refusal/reset/timeout) returns [`StoreShardError::Retryable`] before any
    /// outcome is reported, so the caller can reschedule the whole shard.
    #[tracing::instrument(name = "dimse.op", skip_all, fields(op = "C-STORE", sop_class = sop_class_uid))]
    pub(super) fn do_cstore_shard(
        &self,
        sop_class_uid: &str,
        proposed_ts: &[String],
        items: &mut dyn Iterator<Item = StoreItem>,
        on_result: &mut dyn FnMut(StoreOutcome),
    ) -> Result<(), StoreShardError> {
        let _permit = self.acquire_assoc_permit();

        // Pull items until the first fetchable object; nothing is reported
        // before the association is up, so a transient rejection can retry the
        // whole shard without double-counting (Retryable contract).
        let mut prefetch_failures: Vec<StoreOutcome> = Vec::new();
        let mut first: Option<StoreItem> = None;
        for item in &mut *items {
            if item.object.is_ok() {
                first = Some(item);
                break;
            }
            prefetch_failures.push(StoreOutcome {
                number: item.number,
                error: item.object.err(),
            });
        }
        let Some(first) = first else {
            // Nothing fetchable — no association needed.
            for o in prefetch_failures {
                on_result(o);
            }
            return Ok(());
        };

        let (first_meta_sop_class, first_meta_ts) = {
            let meta = first
                .object
                .as_ref()
                .expect("first item holds an object")
                .meta();
            (
                meta.media_storage_sop_class_uid().trim().to_owned(),
                meta.transfer_syntax().trim().to_owned(),
            )
        };

        // The caller's SOP class comes from an index query for remote sources,
        // which can disagree with the objects themselves (or be missing). The
        // retrieved object's meta header is authoritative: it is what the
        // C-STORE-RQ carries as Affected SOP Class UID, and proposing anything
        // else is both non-conformant and a good way to have the whole
        // association rejected.
        let abstract_syntax = if first_meta_sop_class.is_empty() {
            sop_class_uid
        } else {
            first_meta_sop_class.as_str()
        };
        if abstract_syntax != sop_class_uid {
            warn!(
                "C-STORE shard: proposing SOP class {abstract_syntax} from the object's meta \
                 header instead of the queried {sop_class_uid}"
            );
        }

        // Propose the caller's transfer syntax (known up front for local
        // files) or fall back to the first object's on-the-wire syntax
        // (just-in-time backend retrieval).
        let ts_proposal: Vec<&str> = if proposed_ts.is_empty() {
            vec![first_meta_ts.as_str()]
        } else {
            proposed_ts.iter().map(String::as_str).collect()
        };

        info!(
            "C-STORE shard start: sop_class={abstract_syntax} proposed_ts={ts_proposal:?} addr={}",
            self.config.address
        );

        let mut assoc = establish_dimse_assoc_for(
            with_read_timeout(
                base_assoc_opts(&self.config)
                    .max_pdu_length(self.config.max_pdu_length)
                    .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                    .with_presentation_context(abstract_syntax, ts_proposal),
                self.config.response_timeout_secs,
            ),
            &self.config,
            "C-STORE",
            Some(abstract_syntax),
        )
        .map_err(|e| match e.class {
            EstablishClass::Transient => StoreShardError::Retryable(e.error.0),
            EstablishClass::Permanent => StoreShardError::Fatal(e.error),
        })?;

        let pc = assoc
            .presentation_contexts()
            .first()
            .cloned()
            .ok_or_else(|| {
                StoreShardError::Fatal(BackendError(
                    "C-STORE: no accepted presentation context".to_owned(),
                ))
            })?;
        let negotiated = NegotiatedPc {
            id: pc.id,
            abstract_syntax: abstract_syntax.to_owned(),
            transfer_syntax: pc.transfer_syntax.trim().to_owned(),
            // Chunk by the peer's negotiated max PDU length (minus PDV
            // overhead), not our own config value — the two sides need not
            // match.
            chunk_size: (assoc.acceptor_max_pdu_length() as usize)
                .saturating_sub(6)
                .max(512),
        };
        debug!(
            "C-STORE shard association established: accepted_ts={} pc_id={}",
            negotiated.transfer_syntax, negotiated.id
        );

        // Association is up — report the retrieval failures gathered above.
        for o in prefetch_failures {
            on_result(o);
        }

        let mut msg_id: u16 = 1;
        let mut pending = Some(first);
        let mut stored = 0usize;
        let fatal = loop {
            let item = match pending.take() {
                Some(i) => i,
                None => match items.next() {
                    Some(i) => i,
                    None => break None,
                },
            };
            let obj = match item.object {
                Ok(obj) => obj,
                Err(e) => {
                    on_result(StoreOutcome {
                        number: item.number,
                        error: Some(e),
                    });
                    continue;
                }
            };
            match send_cstore_on_assoc(&mut assoc, &negotiated, &obj, msg_id, &self.config.address)
            {
                Ok(instance_error) => {
                    if instance_error.is_none() {
                        stored += 1;
                    }
                    on_result(StoreOutcome {
                        number: item.number,
                        error: instance_error,
                    });
                    msg_id = msg_id.wrapping_add(1);
                }
                Err(e) => {
                    // Transport-level failure — the association is dead. The
                    // caller accounts for the instances not yet reported.
                    on_result(StoreOutcome {
                        number: item.number,
                        error: Some(e.0.clone()),
                    });
                    break Some(e);
                }
            }
        };

        match fatal {
            None => {
                info!(
                    "C-STORE shard complete: sop_class={abstract_syntax} stored={stored} addr={}",
                    self.config.address
                );
                // Graceful teardown, as in the single-object path.
                if let Err(e) = assoc.release() {
                    debug!("C-STORE shard release failed (data already stored): {e}");
                }
                Ok(())
            }
            Some(e) => {
                let _ = assoc.abort();
                Err(StoreShardError::Fatal(e))
            }
        }
    }
}

/// Send one C-STORE-RQ + dataset on an open association and await the RSP.
///
/// `Ok(None)` = stored; `Ok(Some(message))` = this instance failed but the
/// association remains usable (re-encode error or SCP failure status);
/// `Err` = transport-level failure, the association is unusable.
fn send_cstore_on_assoc(
    assoc: &mut super::assoc::DimseClientAssociation,
    pc: &NegotiatedPc,
    obj: &DefaultDicomObject,
    msg_id: u16,
    addr: &str,
) -> Result<Option<String>, BackendError> {
    let meta = obj.meta();
    let sop_class_uid = meta.media_storage_sop_class_uid().trim().to_owned();
    let sop_instance_uid = meta.media_storage_sop_instance_uid().trim().to_owned();

    // The Affected SOP Class UID must match the presentation context's abstract
    // syntax. A shard whose objects disagree with the SOP class it was grouped
    // by would otherwise send a non-conformant C-STORE-RQ, which some SCPs
    // answer by aborting — taking the rest of the shard down with it. Skipping
    // just the odd instance keeps the association usable.
    if sop_class_uid != pc.abstract_syntax {
        return Ok(Some(format!(
            "C-STORE: SOP class {sop_class_uid} does not match the negotiated \
             presentation context {}",
            pc.abstract_syntax
        )));
    }

    // Re-encode the dataset in the negotiated transfer syntax (a no-op when it
    // matches the stored one). A failure here only skips this instance.
    let Some(ts) = TransferSyntaxRegistry.get(&pc.transfer_syntax) else {
        return Ok(Some(format!(
            "C-STORE: unknown transfer syntax {}",
            pc.transfer_syntax
        )));
    };
    let mut dataset_buf: Vec<u8> = Vec::new();
    if let Err(e) = obj.write_dataset_with_ts(&mut dataset_buf, ts) {
        return Ok(Some(format!("C-STORE: re-encode dataset: {e}")));
    }
    debug!(
        "C-STORE shard instance: sop_instance={sop_instance_uid} msg_id={msg_id} \
         {} bytes, chunk_size={}",
        dataset_buf.len(),
        pc.chunk_size
    );

    let cmd = build_cstore_rq(&sop_class_uid, &sop_instance_uid, msg_id);
    assoc
        .send(&Pdu::PData {
            data: vec![PDataValue {
                presentation_context_id: pc.id,
                value_type: PDataValueType::Command,
                is_last: true,
                data: cmd,
            }],
        })
        .map_err(|e| BackendError(format!("C-STORE: send command: {e}")))?;

    send_dataset_chunks(
        assoc,
        pc.id,
        &dataset_buf,
        pc.chunk_size,
        &sop_instance_uid,
        addr,
    )?;

    receive_cstore_rsp(assoc, &sop_instance_uid)
}

// ── Helpers shared between do_cstore and do_cstore_object ───────────────────

fn send_dataset_chunks(
    assoc: &mut super::assoc::DimseClientAssociation,
    pc_id: u8,
    data: &[u8],
    chunk_size: usize,
    sop_instance_uid: &str,
    addr: &str,
) -> Result<(), BackendError> {
    if data.is_empty() {
        assoc
            .send(&Pdu::PData {
                data: vec![PDataValue {
                    presentation_context_id: pc_id,
                    value_type: PDataValueType::Data,
                    is_last: true,
                    data: Vec::new(),
                }],
            })
            .map_err(|e| BackendError(format!("C-STORE: send dataset: {e}")))?;
    } else {
        let mut offset = 0;
        while offset < data.len() {
            let end = (offset + chunk_size).min(data.len());
            let is_last = end == data.len();
            assoc
                .send(&Pdu::PData {
                    data: vec![PDataValue {
                        presentation_context_id: pc_id,
                        value_type: PDataValueType::Data,
                        is_last,
                        data: data[offset..end].to_vec(),
                    }],
                })
                .map_err(|e| {
                    error!(
                        "C-STORE send chunk failed: offset={offset} end={end} \
                         sop_instance={sop_instance_uid} addr={addr}: {e}"
                    );
                    BackendError(format!("C-STORE: send dataset chunk: {e}"))
                })?;
            offset = end;
        }
    }
    Ok(())
}

/// Await the C-STORE-RSP for one instance.
///
/// `Ok(None)` = success or warning status; `Ok(Some(message))` = the SCP
/// returned a failure status for this instance (the association remains
/// usable for further C-STOREs); `Err` = transport-level failure (the
/// association is dead).
fn receive_cstore_rsp(
    assoc: &mut super::assoc::DimseClientAssociation,
    sop_instance_uid: &str,
) -> Result<Option<String>, BackendError> {
    'recv: loop {
        match assoc
            .receive()
            .map_err(|e| BackendError(format!("C-STORE: receive: {e}")))?
        {
            Pdu::PData { data } => {
                let (cmd_pdv, _) = split_command_data(data);
                if let Some((_, cmd_bytes)) = cmd_pdv {
                    let obj = decode_implicit_le(&cmd_bytes)?;
                    let status = get_u16(&obj, tags::STATUS);
                    if status == 0x0000 {
                        break 'recv; // success
                    } else if status & 0xF000 != 0 {
                        error!(
                            "C-STORE failed: sop_instance={sop_instance_uid} status=0x{status:04X}"
                        );
                        return Ok(Some(format!("C-STORE failed with status 0x{status:04X}")));
                    }
                    warn!(
                        "C-STORE warning status: sop_instance={sop_instance_uid} status=0x{status:04X}"
                    );
                    break 'recv; // warning status — treat as success
                }
            }
            _ => break 'recv,
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::StoreItem;
    use crate::config::DimseConfig;
    use dicom_core::{DataElement, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    const SC_SOP_CLASS: &str = "1.2.840.10008.5.1.4.1.1.7"; // Secondary Capture
    const EXPLICIT_VR_LE: &str = "1.2.840.10008.1.2.1";

    fn sc_object(n: usize) -> DefaultDicomObject {
        let sop_uid = format!("1.2.826.0.1.3680043.9.9999.{n}");
        let root = InMemDicomObject::from_element_iter(vec![
            DataElement::new(tags::SOP_CLASS_UID, VR::UI, SC_SOP_CLASS),
            DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, sop_uid.as_str()),
            DataElement::new(tags::PATIENT_ID, VR::LO, "SHARD-TEST"),
            DataElement::new(tags::INSTANCE_NUMBER, VR::IS, n.to_string()),
        ]);
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(SC_SOP_CLASS)
            .media_storage_sop_instance_uid(sop_uid)
            .transfer_syntax(EXPLICIT_VR_LE)
            .build()
            .unwrap();
        root.with_exact_meta(meta)
    }

    /// End-to-end smoke test of the batched C-STORE path against dcmtk's
    /// `storescp` (must be on PATH):
    /// `cargo test cstore_shard_against_storescp -- --ignored`
    #[test]
    #[ignore = "requires dcmtk storescp on PATH"]
    fn cstore_shard_against_storescp() {
        let out_dir =
            std::env::temp_dir().join(format!("cstore-shard-test-{}", std::process::id()));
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
        // Wait for the SCP to listen.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "storescp did not start"
            );
            std::thread::sleep(Duration::from_millis(50));
        }

        let backend = DimseBackend::new(DimseConfig::new(format!("STORESCP@127.0.0.1:{port}")));
        let mut items = (1..=3).map(|n| StoreItem {
            number: n.to_string(),
            object: Ok(sc_object(n)),
        });
        let mut outcomes = Vec::new();
        let result = backend.do_cstore_shard(
            SC_SOP_CLASS,
            &[EXPLICIT_VR_LE.to_owned()],
            &mut items,
            &mut |o| outcomes.push(o),
        );

        let stored: Vec<_> = std::fs::read_dir(&out_dir).unwrap().collect();
        scp.kill().ok();
        scp.wait().ok();
        std::fs::remove_dir_all(&out_dir).ok();

        assert!(result.is_ok(), "shard store failed");
        assert_eq!(outcomes.len(), 3);
        assert!(outcomes.iter().all(|o| o.error.is_none()), "{outcomes:?}");
        assert_eq!(stored.len(), 3, "expected 3 files stored by storescp");
    }
}
