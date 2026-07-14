//! C-STORE SCU implementation.

use super::BackendError;
use super::DimseBackend;
use super::assoc::{base_assoc_opts, establish_dimse_assoc, with_read_timeout};
use super::attr::get_u16;
use super::pdu::{build_cstore_rq, decode_implicit_le, split_command_data};
use dicom_dictionary_std::tags;
use dicom_encoding::TransferSyntaxIndex;
use dicom_object::DefaultDicomObject;
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use log::{debug, error, info, warn};
use std::time::Duration;

impl DimseBackend {
    #[allow(dead_code)]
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

        let mut assoc = establish_dimse_assoc(
            with_read_timeout(
                base_assoc_opts(&self.config)
                    .max_pdu_length(self.config.max_pdu_length)
                    .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                    .with_presentation_context(&sop_class_uid, vec![&file_ts_uid]),
                self.config.response_timeout_secs,
            ),
            &self.config,
            "C-STORE",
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

        receive_cstore_rsp(&mut assoc, &sop_instance_uid)?;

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

        let mut assoc = establish_dimse_assoc(
            with_read_timeout(
                base_assoc_opts(&self.config)
                    .max_pdu_length(self.config.max_pdu_length)
                    .write_timeout(Duration::from_secs(self.config.connection_timeout_secs))
                    .with_presentation_context(&sop_class_uid, vec![&file_ts_uid]),
                self.config.response_timeout_secs,
            ),
            &self.config,
            "C-STORE",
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

        receive_cstore_rsp(&mut assoc, &sop_instance_uid)?;

        info!("C-STORE (object) complete: sop_instance={sop_instance_uid}");
        // Graceful teardown: A-RELEASE-RQ / A-RELEASE-RP, not A-ABORT. Aborting
        // after a successful C-STORE-RSP is protocol-unclean and makes the SCP
        // log a spurious "association aborted by peer" WARN per instance.
        if let Err(e) = assoc.release() {
            debug!("C-STORE (object) release failed (data already stored): {e}");
        }
        Ok(())
    }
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

fn receive_cstore_rsp(
    assoc: &mut super::assoc::DimseClientAssociation,
    sop_instance_uid: &str,
) -> Result<(), BackendError> {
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
                        return Err(BackendError(format!(
                            "C-STORE failed with status 0x{status:04X}"
                        )));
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
    Ok(())
}
