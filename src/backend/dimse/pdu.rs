//! Constants, command-set building, dataset encode/decode, and PDU helpers.

use super::BackendError;
use super::assoc::DimseClientAssociation;
use crate::backend::{InstanceTransfer, TRANSFER_ABORTED};
use dicom_core::{Tag, VR};
use dicom_dictionary_std::{tags, uids};
use dicom_encoding::TransferSyntaxIndex;
use dicom_object::file::{OpenFileOptions, ReadPreamble};
use dicom_object::{DefaultDicomObject, FileMetaTableBuilder, InMemDicomObject};
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use std::io::Cursor;

// ── SOP class UIDs ───────────────────────────────────────────────────────────

pub(super) const STUDY_ROOT_FIND: &str = uids::STUDY_ROOT_QUERY_RETRIEVE_INFORMATION_MODEL_FIND;
pub(super) const STUDY_ROOT_GET: &str = uids::STUDY_ROOT_QUERY_RETRIEVE_INFORMATION_MODEL_GET;
pub(super) const STUDY_ROOT_MOVE: &str = uids::STUDY_ROOT_QUERY_RETRIEVE_INFORMATION_MODEL_MOVE;

/// Transfer syntax offered in every negotiation.
pub(super) const IMPLICIT_VR_LE: &str = "1.2.840.10008.1.2";

/// Common storage SOP classes proposed for the C-STORE sub-operations of a
/// C-GET (and accepted by the C-MOVE store SCP).
///
/// A SERIES-level C-GET proposes only these: an archive can send an instance
/// only under a context the requester proposed, so a class missing here is a
/// sub-operation the archive must fail. An IMAGE-level C-GET adds the
/// instance's own class when it is not listed.
pub(super) const STORAGE_CLASSES: &[&str] = &[
    "1.2.840.10008.5.1.4.1.1.2",     // CT Image Storage
    "1.2.840.10008.5.1.4.1.1.2.1",   // Enhanced CT Image Storage
    "1.2.840.10008.5.1.4.1.1.4",     // MR Image Storage
    "1.2.840.10008.5.1.4.1.1.4.1",   // Enhanced MR Image Storage
    "1.2.840.10008.5.1.4.1.1.128",   // Positron Emission Tomography Image Storage
    "1.2.840.10008.5.1.4.1.1.130",   // Enhanced PET Image Storage
    "1.2.840.10008.5.1.4.1.1.20",    // Nuclear Medicine Image Storage
    "1.2.840.10008.5.1.4.1.1.6.1",   // Ultrasound Image Storage
    "1.2.840.10008.5.1.4.1.1.3.1",   // Ultrasound Multi-frame Image Storage
    "1.2.840.10008.5.1.4.1.1.12.1",  // X-Ray Angiographic Image Storage
    "1.2.840.10008.5.1.4.1.1.1",     // Computed Radiography Image Storage
    "1.2.840.10008.5.1.4.1.1.1.1",   // Digital X-Ray Image Storage
    "1.2.840.10008.5.1.4.1.1.1.2",   // Digital Mammography X-Ray Image Storage
    "1.2.840.10008.5.1.4.1.1.7",     // Secondary Capture Image Storage
    "1.2.840.10008.5.1.4.1.1.7.1",   // Multi-frame Single Bit SC Image Storage
    "1.2.840.10008.5.1.4.1.1.7.2",   // Multi-frame Grayscale Byte SC Image Storage
    "1.2.840.10008.5.1.4.1.1.7.3",   // Multi-frame Grayscale Word SC Image Storage
    "1.2.840.10008.5.1.4.1.1.7.4",   // Multi-frame True Color SC Image Storage
    "1.2.840.10008.5.1.4.1.1.481.1", // RT Image Storage
    "1.2.840.10008.5.1.4.1.1.481.5", // RT Plan Storage
    "1.2.840.10008.5.1.4.1.1.481.8", // RT Ion Plan Storage
    "1.2.840.10008.5.1.4.1.1.481.2", // RT Dose Storage
    "1.2.840.10008.5.1.4.1.1.481.3", // RT Structure Set Storage
    "1.2.840.10008.5.1.4.1.1.66",    // Raw Data Storage
    "1.2.840.10008.5.1.4.1.1.66.1",  // Spatial Registration Storage
    "1.2.840.10008.5.1.4.1.1.66.3",  // Deformable Spatial Registration Storage
    "1.2.840.10008.5.1.4.1.1.66.4",  // Segmentation Storage
    "1.2.840.10008.5.1.4.1.1.88.11", // Basic Text SR Storage
    "1.2.840.10008.5.1.4.1.1.88.22", // Enhanced SR Storage
    "1.2.840.10008.5.1.4.1.1.88.33", // Comprehensive SR Storage
    "1.2.840.10008.5.1.4.1.1.88.59", // Key Object Selection Document Storage
    "1.2.840.10008.5.1.4.1.1.104.1", // Encapsulated PDF Storage
];

/// RT SOP classes that must only negotiate Implicit VR Little Endian.
/// Many clinical RT systems do not support Explicit VR for these objects.
pub(super) const RT_IMPLICIT_ONLY: &[&str] = &[
    "1.2.840.10008.5.1.4.1.1.481.5", // RT Plan Storage
    "1.2.840.10008.5.1.4.1.1.481.8", // RT Ion Plan Storage
    "1.2.840.10008.5.1.4.1.1.481.2", // RT Dose Storage
    "1.2.840.10008.5.1.4.1.1.481.3", // RT Structure Set Storage
];

// ── DIMSE command field codes ────────────────────────────────────────────────

pub(super) const CF_C_STORE_RQ: u16 = 0x0001;
pub(super) const CF_C_FIND_RQ: u16 = 0x0020;
pub(super) const CF_C_GET_RQ: u16 = 0x0010;
pub(super) const CF_C_MOVE_RQ: u16 = 0x0021;
pub(super) const CF_C_STORE_RSP: u16 = 0x8001;
pub(super) const CF_C_CANCEL_RQ: u16 = 0x0FFF;

/// CommandDataSetType value indicating no dataset follows.
pub(super) const NO_DATASET: u16 = 0x0101;

// ── Command builders ─────────────────────────────────────────────────────────

/// C-FIND-RQ command. `priority`: 0 MEDIUM, 1 HIGH, 2 LOW (PS3.7 9.1.2.1).
pub(super) fn build_cfind_rq(sop_class_uid: &str, message_id: u16, priority: u16) -> Vec<u8> {
    build_command(&[
        (
            tags::AFFECTED_SOP_CLASS_UID,
            VR::UI,
            encode_ui(sop_class_uid),
        ),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_FIND_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(message_id)),
        (tags::PRIORITY, VR::US, encode_u16(priority)),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(0x0001)), // has dataset
    ])
}

/// C-CANCEL-RQ for the request with `message_id` (PS3.7 9.3.2.3).
pub(super) fn build_ccancel_rq(message_id: u16) -> Vec<u8> {
    build_command(&[
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_CANCEL_RQ)),
        (
            tags::MESSAGE_ID_BEING_RESPONDED_TO,
            VR::US,
            encode_u16(message_id),
        ),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(NO_DATASET)),
    ])
}

pub(super) fn build_cget_rq(sop_class_uid: &str, message_id: u16) -> Vec<u8> {
    build_command(&[
        (
            tags::AFFECTED_SOP_CLASS_UID,
            VR::UI,
            encode_ui(sop_class_uid),
        ),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_GET_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(message_id)),
        (tags::PRIORITY, VR::US, encode_u16(0x0000)),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(0x0001)), // has dataset
    ])
}

pub(super) fn build_cmove_rq(
    sop_class_uid: &str,
    move_destination: &str,
    message_id: u16,
) -> Vec<u8> {
    // Elements must be in ascending tag order (DICOM PS3.7).
    // (0000,0002) (0000,0100) (0000,0110) (0000,0600) (0000,0700) (0000,0800)
    build_command(&[
        (
            tags::AFFECTED_SOP_CLASS_UID,
            VR::UI,
            encode_ui(sop_class_uid),
        ),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_MOVE_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(message_id)),
        (tags::MOVE_DESTINATION, VR::AE, encode_ae(move_destination)),
        (tags::PRIORITY, VR::US, encode_u16(0x0000)),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(0x0001)), // has dataset
    ])
}

pub(super) fn build_cstore_rq(
    sop_class_uid: &str,
    sop_instance_uid: &str,
    message_id: u16,
) -> Vec<u8> {
    build_command(&[
        (
            tags::AFFECTED_SOP_CLASS_UID,
            VR::UI,
            encode_ui(sop_class_uid),
        ),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_STORE_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(message_id)),
        (tags::PRIORITY, VR::US, encode_u16(0x0000)),
        (
            tags::AFFECTED_SOP_INSTANCE_UID,
            VR::UI,
            encode_ui(sop_instance_uid),
        ),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(0x0001)), // has dataset
    ])
}

pub(super) fn build_cstore_rsp(
    sop_class_uid: &str,
    sop_instance_uid: &str,
    msg_id_responded_to: u16,
    message_id: u16,
) -> Vec<u8> {
    build_command(&[
        (
            tags::AFFECTED_SOP_CLASS_UID,
            VR::UI,
            encode_ui(sop_class_uid),
        ),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_STORE_RSP)),
        (tags::MESSAGE_ID, VR::US, encode_u16(message_id)),
        (
            tags::MESSAGE_ID_BEING_RESPONDED_TO,
            VR::US,
            encode_u16(msg_id_responded_to),
        ),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(NO_DATASET)),
        (tags::STATUS, VR::US, encode_u16(0x0000)), // success
        (
            tags::AFFECTED_SOP_INSTANCE_UID,
            VR::UI,
            encode_ui(sop_instance_uid),
        ),
    ])
}

/// Build a raw DICOM command set (group 0000, Implicit VR LE) with
/// the CommandGroupLength element (0000,0000) prepended.
pub(super) fn build_command(elements: &[(Tag, VR, Vec<u8>)]) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();
    for (tag, _vr, value) in elements {
        let padded_len = (value.len() + 1) & !1usize; // round up to even
        body.extend_from_slice(&tag.0.to_le_bytes());
        body.extend_from_slice(&tag.1.to_le_bytes());
        body.extend_from_slice(&(padded_len as u32).to_le_bytes());
        body.extend_from_slice(value);
        if value.len() % 2 != 0 {
            body.push(0x00); // zero-pad to even length
        }
    }

    let cgl = body.len() as u32;
    let mut result = Vec::with_capacity(12 + body.len());
    // (0000,0000) CommandGroupLength UL
    result.extend_from_slice(&0x0000u16.to_le_bytes());
    result.extend_from_slice(&0x0000u16.to_le_bytes());
    result.extend_from_slice(&4u32.to_le_bytes());
    result.extend_from_slice(&cgl.to_le_bytes());
    result.extend_from_slice(&body);
    result
}

pub(super) fn encode_u16(v: u16) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

pub(super) fn encode_ui(uid: &str) -> Vec<u8> {
    // UI padding is null (0x00).
    let bytes = uid.as_bytes();
    if bytes.len().is_multiple_of(2) {
        bytes.to_vec()
    } else {
        let mut v = bytes.to_vec();
        v.push(0x00);
        v
    }
}

pub(super) fn encode_ae(ae: &str) -> Vec<u8> {
    // AE padding is space (0x20); trim to 16 chars per DICOM standard.
    let trimmed = ae.trim();
    let truncated = if trimmed.len() > 16 {
        &trimmed[..16]
    } else {
        trimmed
    };
    let bytes = truncated.as_bytes();
    if bytes.len() % 2 == 0 {
        bytes.to_vec()
    } else {
        let mut v = bytes.to_vec();
        v.push(0x20); // space-pad
        v
    }
}

// ── Dataset encode / decode ──────────────────────────────────────────────────

pub(super) fn encode_dataset(
    obj: &InMemDicomObject,
    ts_uid: &str,
) -> Result<Vec<u8>, BackendError> {
    let ts = TransferSyntaxRegistry
        .get(ts_uid)
        .ok_or_else(|| BackendError(format!("Unknown transfer syntax: {ts_uid}")))?;
    let mut buf = Vec::new();
    obj.write_dataset_with_ts(&mut buf, ts)
        .map_err(|e| BackendError(format!("Encode dataset: {e}")))?;
    Ok(buf)
}

pub(super) fn decode_dataset(bytes: &[u8], ts_uid: &str) -> Result<InMemDicomObject, BackendError> {
    let ts = TransferSyntaxRegistry
        .get(ts_uid)
        .ok_or_else(|| BackendError(format!("Unknown transfer syntax: {ts_uid}")))?;
    InMemDicomObject::read_dataset_with_ts(Cursor::new(bytes), ts)
        .map_err(|e| BackendError(format!("Decode dataset: {}", error_chain(&e))))
}

pub(super) fn decode_implicit_le(bytes: &[u8]) -> Result<InMemDicomObject, BackendError> {
    decode_dataset(bytes, IMPLICIT_VR_LE)
}

// ── Command parsing ──────────────────────────────────────────────────────────

/// Return `(status, has_dataset)` from a raw command PDV byte slice.
pub(super) fn parse_status(bytes: &[u8]) -> Result<(u16, bool), BackendError> {
    let (_, status, has_dataset) = parse_command_field_status(bytes)?;
    Ok((status, has_dataset))
}

/// Return `(CommandField, Status, HasDataset)` from a raw command PDV byte slice.
pub(super) fn parse_command_field_status(bytes: &[u8]) -> Result<(u16, u16, bool), BackendError> {
    let obj = decode_implicit_le(bytes)?;
    let command_field = get_u16_raw(&obj, tags::COMMAND_FIELD);
    let status = get_u16_raw(&obj, tags::STATUS);
    let cdst = obj
        .element(tags::COMMAND_DATA_SET_TYPE)
        .ok()
        .and_then(|e| e.value().to_int::<u16>().ok())
        .unwrap_or(NO_DATASET);
    Ok((command_field, status, cdst != NO_DATASET))
}

/// Error Comment (0000,0902) of a raw command PDV, trimmed; empty when the
/// response carries none or the command does not decode.
pub(super) fn parse_error_comment(bytes: &[u8]) -> String {
    decode_implicit_le(bytes)
        .ok()
        .and_then(|obj| {
            obj.element(tags::ERROR_COMMENT)
                .ok()
                .and_then(|e| e.to_str().ok().map(|s| s.trim().to_owned()))
        })
        .unwrap_or_default()
}

/// Offending Element (0000,0901) of a raw command PDV, as `(gggg,eeee)` tags;
/// empty when the response carries none.
pub(super) fn parse_offending_elements(bytes: &[u8]) -> Vec<Tag> {
    let Ok(obj) = decode_implicit_le(bytes) else {
        return Vec::new();
    };
    match obj
        .element(tags::OFFENDING_ELEMENT)
        .ok()
        .and_then(|e| e.value().primitive())
    {
        Some(dicom_core::PrimitiveValue::Tags(t)) => t.to_vec(),
        _ => Vec::new(),
    }
}

/// What a Query/Retrieve failure status means (PS3.4 C.4).
fn qr_status_meaning(status: u16) -> Option<&'static str> {
    Some(match status {
        0x0122 => "SOP class not supported",
        0x0124 => "not authorized",
        0xA700..=0xA7FF => "out of resources",
        0xA801 => "move destination unknown",
        0xA900..=0xA9FF => "identifier does not match SOP class",
        0xAA00..=0xAAFF => "none of the requested frames found",
        0xC000..=0xCFFF => "unable to process",
        0xFE00 => "cancelled",
        _ => return None,
    })
}

/// The error for a DIMSE response with failure status `status`: the status
/// with its meaning, then the archive's own explanation when it sent one —
/// Error Comment (0000,0902) and Offending Element (0000,0901), the only
/// place an SCP says *why* (a missing file, a refused key, …).
pub(super) fn dimse_failure(op: &str, status: u16, cmd_bytes: &[u8]) -> BackendError {
    BackendError(format!("{op} failed: {}", status_detail(status, cmd_bytes)))
}

/// `status 0xC001 (unable to process): <Error Comment> [offending element …]`
/// — the status of a DIMSE response with what the SCP said about it.
pub(super) fn status_detail(status: u16, cmd_bytes: &[u8]) -> String {
    let mut msg = format!("status 0x{status:04X}");
    if let Some(meaning) = qr_status_meaning(status) {
        msg.push_str(&format!(" ({meaning})"));
    }
    let comment = parse_error_comment(cmd_bytes);
    if !comment.is_empty() {
        msg.push_str(&format!(": {comment}"));
    }
    let offending = parse_offending_elements(cmd_bytes);
    if !offending.is_empty() {
        let list: Vec<String> = offending.iter().map(ToString::to_string).collect();
        msg.push_str(&format!(" [offending element {}]", list.join(", ")));
    }
    msg
}

fn get_u16_raw(obj: &InMemDicomObject, tag: dicom_core::Tag) -> u16 {
    obj.element(tag)
        .ok()
        .and_then(|e| e.value().to_int::<u16>().ok())
        .unwrap_or(0)
}

// ── P-DATA helpers ───────────────────────────────────────────────────────────

pub(super) type PDataParts = (Option<(u8, Vec<u8>)>, Option<(u8, Vec<u8>, bool)>);

/// Separate a list of `PDataValue`s into (command_bytes, data_bytes).
pub(super) fn split_command_data(pdvs: Vec<PDataValue>) -> PDataParts {
    let mut cmd: Option<(u8, Vec<u8>)> = None;
    let mut dat: Option<(u8, Vec<u8>, bool)> = None;
    for pdv in pdvs {
        match pdv.value_type {
            PDataValueType::Command => cmd = Some((pdv.presentation_context_id, pdv.data)),
            PDataValueType::Data => {
                dat = Some((pdv.presentation_context_id, pdv.data, pdv.is_last))
            }
        }
    }
    (cmd, dat)
}

/// Receive P-DATA PDUs and accumulate data bytes until `is_last = true`.
/// `initial` holds bytes already extracted from the first PDU (non-final Data PDV).
pub(super) fn collect_data_pdus(
    assoc: &mut DimseClientAssociation,
    initial: Vec<u8>,
) -> Result<Vec<u8>, BackendError> {
    let mut all: Vec<u8> = initial;
    loop {
        match assoc
            .receive()
            .map_err(|e| BackendError(format!("Receive data PDU: {e}")))?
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
                    "Expected P-DATA for dataset fragment".to_owned(),
                ));
            }
        }
    }
}

// ── Reading a dataset off the wire ──────────────────────────────────────────

/// The data fragments of one DIMSE message as a byte stream, pulled off the
/// association only as the reader asks for them — so a parser can stop before
/// the whole dataset has arrived, and the rest need never be transferred.
///
/// `transfer`, when given, is fed every fragment, and a transfer it wants
/// aborted fails the next read with [`TRANSFER_ABORTED`].
pub(super) struct PdvReader<'a> {
    assoc: &'a mut DimseClientAssociation,
    buf: Vec<u8>,
    pos: usize,
    /// The fragment marked last has arrived: nothing more is on the wire.
    last: bool,
    transfer: Option<&'a InstanceTransfer<'a>>,
}

impl<'a> PdvReader<'a> {
    /// `initial` is the data that rode in with the command, `last` whether it
    /// was the final fragment.
    pub(super) fn new(
        assoc: &'a mut DimseClientAssociation,
        initial: Vec<u8>,
        last: bool,
        transfer: Option<&'a InstanceTransfer<'a>>,
    ) -> Self {
        if let Some(t) = transfer {
            t.received(initial.len() as u64);
        }
        Self {
            assoc,
            buf: initial,
            pos: 0,
            last,
            transfer,
        }
    }

    /// Every fragment has arrived, whether or not it has been read.
    pub(super) fn all_received(&self) -> bool {
        self.last
    }

    /// Read and discard the rest of the dataset, leaving the association
    /// ready for the next message.
    pub(super) fn drain(&mut self) -> std::io::Result<()> {
        std::io::copy(self, &mut std::io::sink()).map(|_| ())
    }
}

impl std::io::Read for PdvReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.pos == self.buf.len() {
            if self.last {
                return Ok(0);
            }
            if self.transfer.is_some_and(InstanceTransfer::should_abort) {
                return Err(std::io::Error::other(TRANSFER_ABORTED));
            }
            match self.assoc.receive() {
                Ok(Pdu::PData { data }) => {
                    self.buf.clear();
                    self.pos = 0;
                    for pdv in data {
                        if pdv.value_type == PDataValueType::Data {
                            self.buf.extend_from_slice(&pdv.data);
                            self.last |= pdv.is_last;
                        }
                    }
                    if let Some(t) = self.transfer {
                        t.received(self.buf.len() as u64);
                    }
                }
                Ok(_) => {
                    return Err(std::io::Error::other(
                        "expected P-DATA for dataset fragment",
                    ));
                }
                Err(e) => return Err(std::io::Error::other(format!("receive data PDU: {e}"))),
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Parse a dataset off the wire up to (not including) `stop_tag`, reading no
/// more of it than the parser needs; see [`PdvReader`]. Without a stop tag
/// the whole dataset is parsed as it arrives.
///
/// The dataset arrives without file meta, so a minimal one naming its
/// transfer syntax is put in front and the stream parsed as a Part-10 body —
/// the one parser in dicom-rs that stops at a tag while reading.
pub(super) fn parse_dataset_until(
    reader: &mut PdvReader,
    ts_uid: &str,
    sop_class_uid: &str,
    sop_instance_uid: &str,
    stop_tag: Option<Tag>,
) -> Result<DefaultDicomObject, BackendError> {
    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(sop_class_uid)
        .media_storage_sop_instance_uid(sop_instance_uid)
        .transfer_syntax(ts_uid)
        .build()
        .map_err(|e| BackendError(format!("build file meta: {e}")))?;
    let mut head = b"DICM".to_vec();
    meta.write(&mut head)
        .map_err(|e| BackendError(format!("encode file meta: {e}")))?;
    let mut opts = OpenFileOptions::new().read_preamble(ReadPreamble::Never);
    if let Some(stop) = stop_tag {
        opts = opts.read_until(stop);
    }
    opts.from_reader(std::io::Read::chain(Cursor::new(head), reader))
        .map_err(|e| BackendError(format!("Decode dataset: {}", error_chain(&e))))
}

// ── Object construction from raw bytes ──────────────────────────────────────

/// Decode raw dataset bytes (from a C-STORE-RQ) into a `DefaultDicomObject`
/// without any disk I/O or fake Part-10 serialisation round-trip.
/// Decodes directly to `InMemDicomObject` then attaches minimal file meta.
pub(super) fn parse_as_dcm_object(
    dataset_bytes: &[u8],
    ts_uid: &str,
    sop_class_uid: &str,
    sop_instance_uid: &str,
) -> Result<DefaultDicomObject, BackendError> {
    let dataset = decode_dataset(dataset_bytes, ts_uid)?;
    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(sop_class_uid)
        .media_storage_sop_instance_uid(sop_instance_uid)
        .transfer_syntax(ts_uid)
        .build()
        .map_err(|e| BackendError(format!("C-MOVE: build file meta: {e}")))?;
    Ok(dataset.with_exact_meta(meta))
}

// ── Error helpers ─────────────────────────────────────────────────────────────

/// Walk the full `std::error::Error` source chain and return all messages
/// joined by " → " so that inner errors with byte-position info are visible.
pub(super) fn error_chain(e: &dyn std::error::Error) -> String {
    let mut parts = vec![e.to_string()];
    let mut src = e.source();
    while let Some(s) = src {
        parts.push(s.to_string());
        src = s.source();
    }
    parts.join(" → ")
}
