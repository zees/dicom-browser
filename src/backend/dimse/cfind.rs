//! C-FIND SCU implementation.

use super::BackendError;
use super::DimseBackend;
use super::assoc::{base_assoc_opts, establish_dimse_assoc, with_read_timeout};
use super::pdu::{
    build_cfind_rq, collect_data_pdus, decode_dataset, dimse_failure, encode_dataset, parse_status,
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

    /// Cancellable [`Self::do_cfind`]: aborts the association as soon as
    /// `cancel` is signalled.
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
    /// The receive loop checks the cancel flag before each read, so a query the
    /// user stopped is cut off between PDUs even while an archive is streaming
    /// results fast. An *idle* connection is bounded only by the connection's own
    /// `response_timeout_secs` (0 = block indefinitely) — deliberately not by the
    /// UI's check-in interval, since the user may choose to keep waiting and the
    /// association has to survive that.
    pub(super) fn do_cfind_stream_cancellable(
        &self,
        sop_class_uid: &str,
        identifier: InMemDicomObject,
        cancel: &QueryCancel,
        on_dataset: &mut dyn FnMut(InMemDicomObject),
    ) -> Result<(), BackendError> {
        let read_timeout_secs = self.config.response_timeout_secs;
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
            // Cut off a fast-streaming archive as soon as the user stops the
            // query (the socket read timeout only bounds an *idle* connection).
            if cancel.is_cancelled() {
                let _ = assoc.abort();
                return Err(BackendError("Query stopped".to_owned()));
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
                                    // A refused query must not pass for one
                                    // that matched nothing: a caller diffing
                                    // the answer against a cache would read
                                    // every cached row as gone.
                                    let err = dimse_failure("C-FIND", s, &cmd_bytes);
                                    error!("{err}");
                                    let _ = assoc.release();
                                    return Err(err);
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

#[cfg(test)]
mod tests {
    use super::super::pdu::{build_command, dimse_failure, encode_u16};
    use dicom_core::VR;
    use dicom_dictionary_std::tags;

    #[test]
    fn a_failure_status_carries_the_error_comment() {
        let cmd = build_command(&[
            (tags::STATUS, VR::US, encode_u16(0xC000)),
            (
                tags::ERROR_COMMENT,
                VR::LO,
                b"Extended key 300A0070 needs a series scope".to_vec(),
            ),
        ]);
        let err = dimse_failure("C-FIND", 0xC000, &cmd).to_string();
        assert!(err.contains("0xC000 (unable to process)"), "{err}");
        assert!(err.contains("needs a series scope"), "{err}");
    }

    #[test]
    fn a_failure_without_a_comment_names_the_status() {
        let cmd = build_command(&[(tags::STATUS, VR::US, encode_u16(0xA900))]);
        assert_eq!(
            dimse_failure("C-FIND", 0xA900, &cmd).to_string(),
            "C-FIND failed: status 0xA900 (identifier does not match SOP class)"
        );
    }

    #[test]
    fn a_failure_names_the_offending_element() {
        let mut at = Vec::new();
        at.extend_from_slice(&0x0010u16.to_le_bytes());
        at.extend_from_slice(&0x0020u16.to_le_bytes());
        let cmd = build_command(&[
            (tags::STATUS, VR::US, encode_u16(0xA900)),
            (tags::OFFENDING_ELEMENT, VR::AT, at),
        ]);
        let err = dimse_failure("C-FIND", 0xA900, &cmd).to_string();
        assert!(err.contains("(0010,0020)"), "{err}");
    }
}
