//! C-FIND SCU implementation.
//!
//! One exchange ([`DimseBackend::cfind_exchange`]) reports every response
//! with its status; the browser's own queries ([`DimseBackend::do_cfind_stream_cancellable`]
//! and friends) and the query editor's raw ones ([`DimseBackend::raw_find_with_grace`])
//! are views of it.

use super::BackendError;
use super::DimseBackend;
use super::assoc::{
    DimseClientAssociation, EstablishError, base_assoc_opts, establish_dimse_assoc,
    with_read_timeout,
};
use super::pdu::{
    build_ccancel_rq, build_cfind_rq, collect_data_pdus, decode_dataset, dimse_failure,
    encode_dataset, parse_error_comment, parse_offending_elements, parse_status,
    split_command_data,
};
use crate::backend::{FindEvent, QueryCancel, RawFindRequest};
use dicom_core::header::Header;
use dicom_object::InMemDicomObject;
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use log::{debug, error, info, warn};
use std::time::{Duration, Instant};

/// MessageID of the one C-FIND-RQ an association carries.
const FIND_MESSAGE_ID: u16 = 1;

/// How long a raw query waits for the SCP to answer a C-CANCEL-RQ before it
/// aborts the association.
pub(super) const CANCEL_GRACE: Duration = Duration::from_secs(5);

/// What a stop does to a running C-FIND.
#[derive(Debug, Clone, Copy)]
pub(super) enum OnCancel {
    /// Abort the association at once (the browser's own queries).
    Abort,
    /// Send a C-CANCEL-RQ and keep reading until the final response; abort
    /// only if none arrives within `grace`.
    CCancel { grace: Duration },
}

/// How a C-FIND exchange ended.
pub(super) enum CFindEnd {
    /// The final (non-pending) response, and its raw command set for the
    /// error comment and offending element. The association is released.
    Final {
        status: u16,
        command: Vec<u8>,
        after_cancel: bool,
    },
    /// This side aborted the association: stopped (and, with
    /// [`OnCancel::CCancel`], the SCP did not answer within the grace).
    Aborted { reason: String },
    /// The peer ended the association (A-ABORT or an unexpected PDU)
    /// without a final response.
    PeerEnded { pdu: String },
}

/// One pending response: its status and identifier, `None` when it carried
/// none, `Err` when that did not decode.
type OnPending<'a> = dyn FnMut(u16, Option<Result<InMemDicomObject, BackendError>>) + 'a;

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
    ///
    /// A failure status is `Err`: a refused query must not pass for one that
    /// matched nothing, or a caller diffing the answer against a cache would
    /// read every cached row as gone.
    #[tracing::instrument(
        name = "dimse.op",
        skip_all,
        fields(op = "C-FIND", sop_class = sop_class_uid, status = tracing::field::Empty)
    )]
    pub(super) fn do_cfind_stream_cancellable(
        &self,
        sop_class_uid: &str,
        identifier: InMemDicomObject,
        cancel: &QueryCancel,
        on_dataset: &mut dyn FnMut(InMemDicomObject),
    ) -> Result<(), BackendError> {
        let _permit = self.acquire_assoc_permit();
        let assoc = self.establish_cfind(sop_class_uid)?;
        // From here on the query reached the peer: it is audited however it
        // ends.
        let result = self.cfind_answer(sop_class_uid, &identifier, cancel, assoc, on_dataset);
        self.audit_query(sop_class_uid, &identifier, result.is_ok());
        result
    }

    /// The rest of [`Self::do_cfind_stream_cancellable`] once the
    /// association stands.
    fn cfind_answer(
        &self,
        sop_class_uid: &str,
        identifier: &InMemDicomObject,
        cancel: &QueryCancel,
        assoc: DimseClientAssociation,
        on_dataset: &mut dyn FnMut(InMemDicomObject),
    ) -> Result<(), BackendError> {
        let end = cfind_exchange(
            assoc,
            sop_class_uid,
            0,
            identifier,
            cancel,
            OnCancel::Abort,
            &mut |_status, ds| match ds {
                Some(Ok(obj)) => on_dataset(obj),
                Some(Err(e)) => warn!("C-FIND result parse error: {e}"),
                None => {}
            },
        )?;
        if let CFindEnd::Final { status, .. } = &end {
            tracing::Span::current().record("status", format_args!("0x{status:04X}"));
        }
        match end {
            CFindEnd::Final { status: 0, .. } => Ok(()),
            CFindEnd::Final {
                status, command, ..
            } if status & 0xF000 != 0 => {
                let err = dimse_failure("C-FIND", status, &command);
                error!("{err}");
                Err(err)
            }
            CFindEnd::Final { status, .. } => {
                warn!("C-FIND warning status: 0x{status:04X}");
                Ok(())
            }
            CFindEnd::Aborted { .. } => Err(BackendError("Query stopped".to_owned())),
            // As before the split: the peer ending the association is the end
            // of the answer.
            CFindEnd::PeerEnded { pdu } => {
                warn!("C-FIND: association ended by the peer ({pdu})");
                Ok(())
            }
        }
    }

    /// Query audit for a C-FIND that reached the peer (plan-70 §4): the
    /// identifier as sent, re-encoded in the audit's transfer syntax. Encoded
    /// only while the audit trail is on.
    pub(super) fn audit_query(&self, sop_class_uid: &str, identifier: &InMemDicomObject, ok: bool) {
        if !crate::audit::is_enabled() {
            return;
        }
        let encoded = encode_dataset(identifier, crate::audit::QUERY_TRANSFER_SYNTAX)
            .unwrap_or_else(|e| {
                warn!("C-FIND audit: cannot encode the identifier: {e}");
                Vec::new()
            });
        crate::audit::query(
            crate::audit::Peer::dimse(&self.config.address),
            crate::audit::QueryRecord::Dimse {
                sop_class: sop_class_uid.to_owned(),
                identifier: encoded,
            },
            ok,
        );
    }

    /// An association proposing `sop_class_uid` only.
    fn establish_cfind(
        &self,
        sop_class_uid: &str,
    ) -> Result<DimseClientAssociation, EstablishError> {
        establish_dimse_assoc(
            with_read_timeout(
                base_assoc_opts(&self.config)
                    .with_abstract_syntax(sop_class_uid)
                    .max_pdu_length(self.config.max_pdu_length)
                    .write_timeout(Duration::from_secs(self.config.connection_timeout_secs)),
                self.config.response_timeout_secs,
            ),
            &self.config,
            "C-FIND",
        )
    }

    /// [`DicomBackend::raw_find`](crate::backend::DicomBackend::raw_find),
    /// waiting `grace` for an answer to a C-CANCEL-RQ.
    #[tracing::instrument(name = "dimse.op", skip_all, fields(op = "C-FIND raw"))]
    pub(super) fn raw_find_with_grace(
        &self,
        req: &RawFindRequest,
        cancel: &QueryCancel,
        grace: Duration,
        on_event: &mut dyn FnMut(FindEvent),
    ) -> Result<(), BackendError> {
        let start = Instant::now();
        let sop_class = req.sop_class();
        // The identifier holds PHI: tags at info, values at debug only.
        let keys: Vec<String> = req.identifier.iter().map(|e| e.tag().to_string()).collect();
        info!(
            "raw C-FIND: model={:?} sop_class={sop_class} priority={} keys=[{}]",
            req.model,
            req.priority,
            keys.join(" ")
        );
        debug!("raw C-FIND identifier: {:?}", req.identifier);

        let _permit = self.acquire_assoc_permit();
        let assoc = match self.establish_cfind(sop_class) {
            Ok(a) => a,
            Err(e) if e.peer_rejected || e.no_presentation_context => {
                let reason = if e.no_presentation_context {
                    format!("presentation context rejected: the SCP does not serve {sop_class}")
                } else {
                    e.error.0
                };
                info!("raw C-FIND: rejected ({reason})");
                on_event(FindEvent::Rejected {
                    reason,
                    elapsed: start.elapsed(),
                });
                return Ok(());
            }
            Err(e) => return Err(e.error),
        };
        let mut responses = 0usize;
        let end = cfind_exchange(
            assoc,
            sop_class,
            req.priority,
            &req.identifier,
            cancel,
            OnCancel::CCancel { grace },
            &mut |status, ds| {
                responses += 1;
                let (identifier, decode_error) = match ds {
                    Some(Ok(obj)) => (Some(obj), None),
                    Some(Err(e)) => (None, Some(e.0)),
                    None => (None, None),
                };
                on_event(FindEvent::Response {
                    status,
                    identifier,
                    decode_error,
                    elapsed: start.elapsed(),
                });
            },
        );
        // Answered means a final status that is not a failure.
        let answered = matches!(&end, Ok(CFindEnd::Final { status, .. }) if status & 0xF000 == 0);
        self.audit_query(sop_class, &req.identifier, answered);
        let end = end?;
        let elapsed = start.elapsed();
        let event = match end {
            CFindEnd::Final {
                status,
                command,
                after_cancel,
            } => {
                info!(
                    "raw C-FIND: {responses} pending response(s), final status 0x{status:04X}{}",
                    if after_cancel { " after C-CANCEL" } else { "" }
                );
                FindEvent::Done {
                    status,
                    error_comment: parse_error_comment(&command),
                    offending: parse_offending_elements(&command),
                    after_cancel,
                    elapsed,
                }
            }
            CFindEnd::Aborted { reason } => {
                info!("raw C-FIND: {responses} pending response(s), aborted: {reason}");
                FindEvent::Aborted {
                    by_peer: false,
                    reason,
                    elapsed,
                }
            }
            CFindEnd::PeerEnded { pdu } => {
                info!("raw C-FIND: {responses} pending response(s), ended by the peer: {pdu}");
                FindEvent::Aborted {
                    by_peer: true,
                    reason: pdu,
                    elapsed,
                }
            }
        };
        on_event(event);
        Ok(())
    }
}

/// Send one C-FIND-RQ on `assoc` and read the responses to the end, which
/// also ends the association (released after a final response, aborted on a
/// stop). `Err` only for a transport failure.
pub(super) fn cfind_exchange(
    mut assoc: DimseClientAssociation,
    sop_class_uid: &str,
    priority: u16,
    identifier: &InMemDicomObject,
    cancel: &QueryCancel,
    on_cancel: OnCancel,
    on_pending: &mut OnPending<'_>,
) -> Result<CFindEnd, BackendError> {
    let pc = assoc
        .presentation_contexts()
        .first()
        .cloned()
        .ok_or_else(|| BackendError("No accepted presentation contexts".to_owned()))?;

    // Encode the query identifier in the negotiated transfer syntax.
    let id_bytes = encode_dataset(identifier, &pc.transfer_syntax)?;
    // Send C-FIND-RQ command + identifier in a single P-DATA-TF PDU
    // so they go out in one TCP write and avoid a Nagle algorithm delay.
    assoc
        .send(&Pdu::PData {
            data: vec![
                PDataValue {
                    presentation_context_id: pc.id,
                    value_type: PDataValueType::Command,
                    is_last: true,
                    data: build_cfind_rq(sop_class_uid, FIND_MESSAGE_ID, priority),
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

    // Set once a C-CANCEL-RQ went out: the time by which the SCP must have
    // sent its final response.
    let mut cancel_deadline: Option<Instant> = None;
    loop {
        if cancel.is_cancelled() {
            match (on_cancel, cancel_deadline) {
                (OnCancel::Abort, _) => {
                    // Cut off a fast-streaming archive as soon as the user
                    // stops the query (the socket read timeout only bounds an
                    // *idle* connection).
                    let _ = assoc.abort();
                    return Ok(CFindEnd::Aborted {
                        reason: "stopped".to_owned(),
                    });
                }
                (OnCancel::CCancel { grace }, None) => {
                    debug!("C-FIND: sending C-CANCEL-RQ");
                    assoc
                        .send(&Pdu::PData {
                            data: vec![PDataValue {
                                presentation_context_id: pc.id,
                                value_type: PDataValueType::Command,
                                is_last: true,
                                data: build_ccancel_rq(FIND_MESSAGE_ID),
                            }],
                        })
                        .map_err(|e| BackendError(format!("Send C-CANCEL-RQ: {e}")))?;
                    cancel_deadline = Some(Instant::now() + grace);
                }
                (OnCancel::CCancel { grace }, Some(deadline)) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        let _ = assoc.abort();
                        return Ok(CFindEnd::Aborted {
                            reason: format!(
                                "the SCP did not end the query within {:.1} s of the C-CANCEL-RQ",
                                grace.as_secs_f32()
                            ),
                        });
                    }
                    // Bound the wait for the next PDU by what is left.
                    let _ = assoc.set_read_timeout(Some(left));
                }
            }
        }
        let pdu = match assoc.receive() {
            Ok(pdu) => pdu,
            // After a C-CANCEL-RQ a read error is (almost always) the grace
            // timing out: the SCP never answered.
            Err(e) if cancel_deadline.is_some() => {
                let _ = assoc.abort();
                return Ok(CFindEnd::Aborted {
                    reason: format!("no final response after the C-CANCEL-RQ ({e})"),
                });
            }
            Err(e) => return Err(BackendError(format!("Receive: {e}"))),
        };
        let Pdu::PData { data } = pdu else {
            let pdu = pdu_name(&pdu);
            let _ = assoc.release();
            return Ok(CFindEnd::PeerEnded { pdu });
        };
        let (cmd_pdv, data_pdv) = split_command_data(data);
        let Some((_, cmd_bytes)) = cmd_pdv else {
            continue;
        };
        let (status, has_dataset) = parse_status(&cmd_bytes)?;
        if !matches!(status, 0xFF00 | 0xFF01) {
            let _ = assoc.release();
            return Ok(CFindEnd::Final {
                status,
                command: cmd_bytes,
                after_cancel: cancel_deadline.is_some(),
            });
        }
        // Pending: the identifier follows.
        let id_data = match data_pdv {
            Some((_, d, true)) => d,
            Some((_, initial, false)) => collect_data_pdus(&mut assoc, initial)?,
            None if has_dataset => collect_data_pdus(&mut assoc, Vec::new())?,
            None => {
                on_pending(status, None);
                continue;
            }
        };
        on_pending(status, Some(decode_dataset(&id_data, &pc.transfer_syntax)));
    }
}

/// A short name for a PDU that ended a C-FIND.
fn pdu_name(pdu: &Pdu) -> String {
    match pdu {
        Pdu::AbortRQ { source } => format!("A-ABORT ({source:?})"),
        Pdu::ReleaseRQ => "A-RELEASE-RQ".to_owned(),
        other => format!("unexpected PDU {other:?}"),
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

    // ── raw_find against a scripted SCP (plan-83 phase 2) ──

    use super::super::DimseBackend;
    use super::super::pdu::{STUDY_ROOT_FIND, decode_implicit_le, encode_dataset, encode_ui};
    use super::{CFindEnd, FindEvent, QueryCancel, RawFindRequest};
    use crate::backend::{DicomBackend, RAW_FIND_UNSUPPORTED};
    use crate::config::DimseConfig;
    use crate::dicomhelper::qr_keys::{InfoModel, QrLevel, TemplateKind, template};
    use dicom_core::header::Header;
    use dicom_core::{DataElement, Tag};
    use dicom_object::InMemDicomObject;
    use dicom_ul::association::server::ServerAssociationOptions;
    use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
    use std::sync::Arc;
    use std::time::Duration;

    const CF_C_FIND_RSP: u16 = 0x8020;

    /// What the fake SCP does after it has received the C-FIND-RQ, in order.
    enum Reply {
        /// A pending response (`FF00`/`FF01`) with this identifier.
        Pending(u16, InMemDicomObject),
        /// The final response.
        Final {
            status: u16,
            comment: Option<&'static str>,
            offending: Vec<Tag>,
        },
        /// Wait for a C-CANCEL-RQ before going on.
        AwaitCancel,
        /// Answer nothing more; only watch how the association ends.
        Silence,
    }

    fn final_status(status: u16) -> Reply {
        Reply::Final {
            status,
            comment: None,
            offending: Vec::new(),
        }
    }

    /// What the fake SCP saw: the C-FIND-RQ's Affected SOP Class and Priority,
    /// the identifier, and how the association went on (`C-CANCEL`,
    /// `release`, `abort`, `closed`).
    #[derive(Debug, Default)]
    struct Seen {
        sop_class: String,
        priority: u16,
        identifier: Option<InMemDicomObject>,
        events: Vec<&'static str>,
    }

    fn rsp(status: u16, has_data: bool, comment: Option<&str>, offending: &[Tag]) -> Vec<u8> {
        let mut els = vec![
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
                encode_u16(if has_data { 0x0000 } else { 0x0101 }),
            ),
            (tags::STATUS, VR::US, encode_u16(status)),
        ];
        if !offending.is_empty() {
            let mut at = Vec::new();
            for t in offending {
                at.extend_from_slice(&t.0.to_le_bytes());
                at.extend_from_slice(&t.1.to_le_bytes());
            }
            els.push((tags::OFFENDING_ELEMENT, VR::AT, at));
        }
        if let Some(c) = comment {
            els.push((tags::ERROR_COMMENT, VR::LO, c.as_bytes().to_vec()));
        }
        build_command(&els)
    }

    /// A one-association C-FIND SCP serving Study Root only, playing `script`.
    /// Returns the backend address and what the SCP saw.
    fn fake_scp(script: Vec<Reply>) -> (String, std::thread::JoinHandle<Seen>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut seen = Seen::default();
            let (sock, _) = listener.accept().unwrap();
            let opts = ServerAssociationOptions::new()
                .accept_any()
                .ae_title("FAKE")
                .with_abstract_syntax(STUDY_ROOT_FIND);
            let Ok(mut assoc) = opts.establish(sock) else {
                seen.events.push("closed");
                return seen;
            };
            let Some(pc) = assoc.presentation_contexts().first().cloned() else {
                seen.events.push("closed");
                return seen;
            };
            // The C-FIND-RQ: command and identifier.
            let mut cmd = None;
            while seen.identifier.is_none() {
                match assoc.receive() {
                    Ok(Pdu::PData { data }) => {
                        for pdv in data {
                            match pdv.value_type {
                                PDataValueType::Command => {
                                    cmd = Some(decode_implicit_le(&pdv.data).unwrap())
                                }
                                PDataValueType::Data => {
                                    seen.identifier = Some(
                                        super::decode_dataset(&pdv.data, &pc.transfer_syntax)
                                            .unwrap(),
                                    )
                                }
                            }
                        }
                    }
                    _ => {
                        seen.events.push("closed");
                        return seen;
                    }
                }
            }
            let cmd = cmd.unwrap();
            seen.sop_class = cmd
                .get(tags::AFFECTED_SOP_CLASS_UID)
                .unwrap()
                .to_str()
                .unwrap()
                .trim_end_matches('\0')
                .to_owned();
            seen.priority = cmd.get(tags::PRIORITY).unwrap().to_int().unwrap();

            let send =
                |assoc: &mut dicom_ul::association::ServerAssociation<std::net::TcpStream>,
                 command: Vec<u8>,
                 data: Option<Vec<u8>>| {
                    let mut pdvs = vec![PDataValue {
                        presentation_context_id: pc.id,
                        value_type: PDataValueType::Command,
                        is_last: true,
                        data: command,
                    }];
                    if let Some(d) = data {
                        pdvs.push(PDataValue {
                            presentation_context_id: pc.id,
                            value_type: PDataValueType::Data,
                            is_last: true,
                            data: d,
                        });
                    }
                    assoc.send(&Pdu::PData { data: pdvs }).unwrap();
                };
            for reply in script {
                match reply {
                    Reply::Pending(status, ds) => {
                        let data = encode_dataset(&ds, &pc.transfer_syntax).unwrap();
                        send(&mut assoc, rsp(status, true, None, &[]), Some(data));
                    }
                    Reply::Final {
                        status,
                        comment,
                        offending,
                    } => send(&mut assoc, rsp(status, false, comment, &offending), None),
                    Reply::AwaitCancel => loop {
                        match assoc.receive() {
                            Ok(Pdu::PData { data }) => {
                                let c = decode_implicit_le(&data[0].data).unwrap();
                                let field: u16 =
                                    c.get(tags::COMMAND_FIELD).unwrap().to_int().unwrap();
                                if field == super::super::pdu::CF_C_CANCEL_RQ {
                                    seen.events.push("C-CANCEL");
                                    break;
                                }
                            }
                            _ => {
                                seen.events.push("closed");
                                return seen;
                            }
                        }
                    },
                    Reply::Silence => break,
                }
            }
            // How the association ends.
            loop {
                match assoc.receive() {
                    Ok(Pdu::ReleaseRQ) => {
                        let _ = assoc.send(&Pdu::ReleaseRP);
                        seen.events.push("release");
                        break;
                    }
                    Ok(Pdu::AbortRQ { .. }) => {
                        seen.events.push("abort");
                        break;
                    }
                    Ok(Pdu::PData { .. }) => seen.events.push("C-CANCEL"),
                    Ok(_) => {}
                    Err(_) => {
                        seen.events.push("closed");
                        break;
                    }
                }
            }
            seen
        });
        (format!("FAKE@127.0.0.1:{}", addr.port()), handle)
    }

    fn backend(address: String) -> DimseBackend {
        DimseBackend::new(DimseConfig {
            address,
            response_timeout_secs: 10,
            ..DimseConfig::default()
        })
    }

    fn study_query() -> InMemDicomObject {
        let mut id = template(
            InfoModel::StudyRoot,
            QrLevel::Study,
            TemplateKind::Minimal,
            None,
        )
        .unwrap();
        id.put(DataElement::new(tags::PATIENT_NAME, VR::PN, "Doe*"));
        id
    }

    fn study(uid: &str) -> InMemDicomObject {
        InMemDicomObject::from_element_iter([
            DataElement::new(tags::QUERY_RETRIEVE_LEVEL, VR::CS, "STUDY"),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, uid),
        ])
    }

    /// Run a raw query; `stop_after` responses in, the query is stopped.
    fn run_raw(
        be: &DimseBackend,
        req: &RawFindRequest,
        stop_after: Option<usize>,
        grace: Duration,
    ) -> Vec<FindEvent> {
        let cancel = QueryCancel::new();
        let mut events = Vec::new();
        be.raw_find_with_grace(req, &cancel, grace, &mut |e| {
            events.push(e);
            if stop_after.is_some_and(|n| events.len() >= n) {
                cancel.cancel();
            }
        })
        .unwrap();
        // The contract: exactly one terminal event, last.
        let terminal: Vec<bool> = events.iter().map(FindEvent::is_terminal).collect();
        assert_eq!(terminal.iter().filter(|t| **t).count(), 1, "{events:#?}");
        assert_eq!(terminal.last(), Some(&true), "{events:#?}");
        events
    }

    fn response_uid(e: &FindEvent) -> (u16, String) {
        match e {
            FindEvent::Response {
                status,
                identifier: Some(id),
                ..
            } => (
                *status,
                id.get(tags::STUDY_INSTANCE_UID)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .trim_end_matches('\0')
                    .to_owned(),
            ),
            other => panic!("not a response with an identifier: {other:?}"),
        }
    }

    #[test]
    fn raw_find_reports_every_response_and_sends_the_identifier_as_built() {
        let (addr, scp) = fake_scp(vec![
            Reply::Pending(0xFF00, study("1.1")),
            Reply::Pending(0xFF01, study("1.2")),
            final_status(0x0000),
        ]);
        let mut req = RawFindRequest::new(InfoModel::StudyRoot, study_query());
        req.priority = crate::backend::PRIORITY_LOW;
        let events = run_raw(&backend(addr), &req, None, Duration::from_secs(5));
        assert_eq!(events.len(), 3, "{events:#?}");
        assert_eq!(response_uid(&events[0]), (0xFF00, "1.1".to_owned()));
        assert_eq!(response_uid(&events[1]), (0xFF01, "1.2".to_owned()));
        assert!(
            matches!(
                events[2],
                FindEvent::Done {
                    status: 0,
                    after_cancel: false,
                    ..
                }
            ),
            "{:?}",
            events[2]
        );

        let seen = scp.join().unwrap();
        assert_eq!(seen.sop_class, STUDY_ROOT_FIND);
        assert_eq!(seen.priority, crate::backend::PRIORITY_LOW);
        // Nothing added: no SpecificCharacterSet behind the user's back.
        let sent: Vec<Tag> = seen.identifier.unwrap().iter().map(|e| e.tag()).collect();
        let built: Vec<Tag> = req.identifier.iter().map(|e| e.tag()).collect();
        assert_eq!(sent, built);
        assert_eq!(seen.events, ["release"]);
    }

    #[test]
    fn a_failure_status_is_a_result_not_an_error() {
        for status in [0xA700, 0xA900, 0xC000] {
            let (addr, scp) = fake_scp(vec![
                Reply::Pending(0xFF00, study("1.1")),
                Reply::Final {
                    status,
                    comment: Some("Key not supported"),
                    offending: vec![tags::PATIENT_NAME],
                },
            ]);
            let req = RawFindRequest::new(InfoModel::StudyRoot, study_query());
            let events = run_raw(&backend(addr), &req, None, Duration::from_secs(5));
            assert_eq!(events.len(), 2, "{events:#?}");
            match &events[1] {
                FindEvent::Done {
                    status: s,
                    error_comment,
                    offending,
                    ..
                } => {
                    assert_eq!(*s, status);
                    assert!(
                        error_comment.contains("Key not supported"),
                        "{error_comment}"
                    );
                    assert_eq!(offending, &[tags::PATIENT_NAME]);
                }
                other => panic!("{other:?}"),
            }
            assert_eq!(scp.join().unwrap().events, ["release"]);
        }
    }

    #[test]
    fn the_browsers_own_queries_keep_their_semantics() {
        // FF01 is still a result...
        let (addr, scp) = fake_scp(vec![
            Reply::Pending(0xFF01, study("1.1")),
            final_status(0x0000),
        ]);
        let got = backend(addr)
            .do_cfind(STUDY_ROOT_FIND, study_query())
            .unwrap();
        assert_eq!(got.len(), 1);
        scp.join().unwrap();
        // ...and a failure is still Err, with the SCP's explanation.
        let (addr, scp) = fake_scp(vec![
            Reply::Pending(0xFF00, study("1.1")),
            Reply::Final {
                status: 0xC000,
                comment: Some("No such key"),
                offending: vec![],
            },
        ]);
        let err = backend(addr)
            .do_cfind(STUDY_ROOT_FIND, study_query())
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("0xC000") && err.contains("No such key"),
            "{err}"
        );
        scp.join().unwrap();
    }

    #[test]
    fn a_stop_sends_c_cancel_and_the_scp_can_honour_it() {
        let (addr, scp) = fake_scp(vec![
            Reply::Pending(0xFF00, study("1.1")),
            Reply::AwaitCancel,
            final_status(0xFE00),
        ]);
        let req = RawFindRequest::new(InfoModel::StudyRoot, study_query());
        let events = run_raw(&backend(addr), &req, Some(1), Duration::from_secs(5));
        assert_eq!(events.len(), 2, "{events:#?}");
        assert!(
            matches!(
                events[1],
                FindEvent::Done {
                    status: 0xFE00,
                    after_cancel: true,
                    ..
                }
            ),
            "{:?}",
            events[1]
        );
        assert_eq!(scp.join().unwrap().events, ["C-CANCEL", "release"]);
    }

    #[test]
    fn a_c_cancel_the_scp_ignores_ends_in_an_abort() {
        let (addr, scp) = fake_scp(vec![Reply::Pending(0xFF00, study("1.1")), Reply::Silence]);
        let req = RawFindRequest::new(InfoModel::StudyRoot, study_query());
        let events = run_raw(&backend(addr), &req, Some(1), Duration::from_millis(300));
        assert_eq!(events.len(), 2, "{events:#?}");
        assert!(
            matches!(events[1], FindEvent::Aborted { by_peer: false, .. }),
            "{:?}",
            events[1]
        );
        let seen = scp.join().unwrap();
        assert_eq!(seen.events.first(), Some(&"C-CANCEL"));
        assert!(
            matches!(seen.events.last(), Some(&"abort") | Some(&"closed")),
            "{:?}",
            seen.events
        );
    }

    #[test]
    fn the_browsers_own_stop_still_aborts_at_once() {
        let (addr, scp) = fake_scp(vec![Reply::Pending(0xFF00, study("1.1")), Reply::Silence]);
        let be = backend(addr);
        let assoc = be.establish_cfind(STUDY_ROOT_FIND).ok().unwrap();
        let cancel = QueryCancel::new();
        let end = super::cfind_exchange(
            assoc,
            STUDY_ROOT_FIND,
            0,
            &study_query(),
            &cancel,
            super::OnCancel::Abort,
            &mut |_, _| cancel.cancel(),
        )
        .unwrap();
        assert!(matches!(end, CFindEnd::Aborted { .. }));
        let seen = scp.join().unwrap();
        assert!(!seen.events.contains(&"C-CANCEL"), "{:?}", seen.events);
    }

    #[test]
    fn an_unserved_sop_class_is_rejected_as_a_result() {
        let (addr, scp) = fake_scp(vec![]);
        // The fake serves Study Root only.
        let req = RawFindRequest::new(InfoModel::PatientRoot, study_query());
        let events = run_raw(&backend(addr), &req, None, Duration::from_secs(5));
        match events.as_slice() {
            [FindEvent::Rejected { reason, .. }] => {
                assert!(reason.contains("presentation context"), "{reason}")
            }
            other => panic!("{other:#?}"),
        }
        scp.join().unwrap();
    }

    /// The trap of plan-83 §4: a decorator that forgets to delegate would
    /// answer with the trait's default and quietly turn the feature off.
    #[test]
    fn decorated_dimse_backends_delegate_raw_find() {
        let dimse: Arc<dyn DicomBackend> = Arc::new(backend("NONE@127.0.0.1:1".to_owned()));
        let (cache, dir) = crate::instance_cache::tests::tmp_cache("raw_find_delegation");
        let decorated: [Arc<dyn DicomBackend>; 2] = [
            Arc::new(crate::backend::caching_backend::CachingBackend::new(
                Arc::clone(&dimse),
                cache,
                "dimse:none".to_owned(),
            )),
            Arc::new(crate::backend::recording_backend::RecordingBackend::new(
                Arc::clone(&dimse),
                Arc::default(),
            )),
        ];
        let req = RawFindRequest::new(InfoModel::StudyRoot, study_query());
        for be in decorated {
            let mut events = Vec::new();
            let result = be.raw_find(&req, &QueryCancel::none(), &mut |e| events.push(e));
            // Nothing listens on port 1: a transport error, not "unsupported".
            match result {
                Err(e) => assert_ne!(e.0, RAW_FIND_UNSUPPORTED),
                Ok(()) => assert!(!events.is_empty()),
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
