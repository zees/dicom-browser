//! C-FIND SCU implementation.

use super::BackendError;
use super::DimseBackend;
use super::assoc::{base_assoc_opts, establish_dimse_assoc, with_read_timeout};
use super::pdu::{
    build_cfind_rq, collect_data_pdus, decode_dataset, encode_dataset, parse_status,
    split_command_data,
};
use crate::backend::QueryCancel;
use dicom_object::InMemDicomObject;
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use log::{error, warn};
use std::time::Duration;

impl DimseBackend {
    /// Establish an association and run a C-FIND query, returning all results.
    pub(super) fn do_cfind(
        &self,
        sop_class_uid: &str,
        identifier: InMemDicomObject,
    ) -> Result<Vec<InMemDicomObject>, BackendError> {
        self.do_cfind_cancellable(sop_class_uid, identifier, &QueryCancel::none())
    }

    /// Cancellable [`Self::do_cfind`]: bounds the query by the timeout carried in
    /// `cancel` and aborts the association when it fires.
    pub(super) fn do_cfind_cancellable(
        &self,
        sop_class_uid: &str,
        identifier: InMemDicomObject,
        cancel: &QueryCancel,
    ) -> Result<Vec<InMemDicomObject>, BackendError> {
        let mut results = Vec::new();
        self.do_cfind_stream_cancellable(sop_class_uid, identifier, cancel, &mut |obj| {
            results.push(obj)
        })?;
        Ok(results)
    }

    /// Establish an association and run a C-FIND query, streaming each Pending
    /// identifier dataset immediately to `on_dataset`.
    pub(super) fn do_cfind_stream(
        &self,
        sop_class_uid: &str,
        identifier: InMemDicomObject,
        on_dataset: &mut dyn FnMut(InMemDicomObject),
    ) -> Result<(), BackendError> {
        self.do_cfind_stream_cancellable(
            sop_class_uid,
            identifier,
            &QueryCancel::none(),
            on_dataset,
        )
    }

    /// Cancellable [`Self::do_cfind_stream`].
    ///
    /// When `cancel` carries a deadline, the association's socket read timeout is
    /// bounded to the remaining budget (so a hung archive unblocks at the
    /// deadline) and the receive loop checks the cancel flag before each read
    /// (so a fast-streaming archive is still cut off once the deadline passes).
    pub(super) fn do_cfind_stream_cancellable(
        &self,
        sop_class_uid: &str,
        identifier: InMemDicomObject,
        cancel: &QueryCancel,
        on_dataset: &mut dyn FnMut(InMemDicomObject),
    ) -> Result<(), BackendError> {
        // A deadline bounds the socket read; otherwise keep the configured
        // response timeout (0 = block indefinitely).
        let read_timeout_secs = match cancel.remaining() {
            Some(d) => d.as_secs().max(1),
            None => self.config.response_timeout_secs,
        };
        let _permit = self.acquire_assoc_permit();
        let mut assoc = establish_dimse_assoc(
            with_read_timeout(
                base_assoc_opts(&self.config)
                    .with_abstract_syntax(sop_class_uid)
                    .max_pdu_length(self.config.max_pdu_length)
                    .write_timeout(Duration::from_secs(self.config.connection_timeout_secs)),
                read_timeout_secs,
            ),
            &self.config,
            "C-FIND",
        )?;

        let pc = assoc
            .presentation_contexts()
            .first()
            .cloned()
            .ok_or_else(|| BackendError("No accepted presentation contexts".to_owned()))?;

        // Encode the query identifier in the negotiated transfer syntax.
        let id_bytes = encode_dataset(&identifier, &pc.transfer_syntax)?;
        // Send C-FIND-RQ command + identifier in a single P-DATA-TF PDU
        // so they go out in one TCP write and avoid a Nagle algorithm delay.
        assoc
            .send(&Pdu::PData {
                data: vec![
                    PDataValue {
                        presentation_context_id: pc.id,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: build_cfind_rq(sop_class_uid, 1),
                    },
                    PDataValue {
                        presentation_context_id: pc.id,
                        value_type: PDataValueType::Data,
                        is_last: true,
                        data: id_bytes,
                    },
                ],
            })
            .map_err(|e| BackendError(format!("Send C-FIND-RQ: {e}")))?;

        'recv: loop {
            // Cut off a fast-streaming archive once the deadline passes (the
            // socket read timeout only bounds an *idle* connection).
            if cancel.is_cancelled() {
                let _ = assoc.abort();
                return Err(BackendError("Query cancelled (timed out)".to_owned()));
            }
            match assoc
                .receive()
                .map_err(|e| BackendError(format!("Receive: {e}")))?
            {
                Pdu::PData { data } => {
                    let (cmd_pdv, data_pdv) = split_command_data(data);
                    if let Some((_, cmd_bytes)) = cmd_pdv {
                        let (status, has_dataset) = parse_status(&cmd_bytes)?;
                        match status {
                            0x0000 => break 'recv,
                            0xFF00 | 0xFF01 => {
                                // Pending — the identifier follows.
                                let id_data = match data_pdv {
                                    Some((_, d, true)) => d,
                                    Some((_, initial, false)) => {
                                        collect_data_pdus(&mut assoc, initial)?
                                    }
                                    None if has_dataset => {
                                        collect_data_pdus(&mut assoc, Vec::new())?
                                    }
                                    None => continue 'recv,
                                };
                                match decode_dataset(&id_data, &pc.transfer_syntax) {
                                    Ok(obj) => on_dataset(obj),
                                    Err(e) => {
                                        warn!("C-FIND result parse error: {e}");
                                    }
                                }
                            }
                            s => {
                                if s & 0xF000 != 0 {
                                    error!("C-FIND error status: 0x{s:04X}");
                                    break 'recv; // failure
                                } else {
                                    warn!("C-FIND warning status: 0x{s:04X}");
                                }
                            }
                        }
                    }
                }
                _ => break 'recv,
            }
        }

        let _ = assoc.release();
        Ok(())
    }
}
