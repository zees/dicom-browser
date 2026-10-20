//! DIMSE dissector: PDU framing, A-ASSOCIATE decoding, P-DATA reassembly and
//! command/dataset parsing for one connection.
//!
//! Framing and PDV accumulation are ported from `dicom-trace`'s `dimse.rs`;
//! A-ASSOCIATE-RQ/AC decoding is `dicom_ul::pdu::read_pdu` with a lenient
//! item walk as fallback (plan-65 R1), commands and datasets are parsed with
//! `dicom-object`. Fixes D5 (responses pair via (0000,0120)), D6 (PDU length
//! sanity, resync after a gap) and D7 (AC contexts joined to RQ by ID).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use dicom_core::Tag;
use dicom_core::value::{PrimitiveValue, Value};
use dicom_encoding::TransferSyntaxIndex as _;
use dicom_encoding::transfer_syntax::TransferSyntax;
use dicom_object::InMemDicomObject;
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use dicom_ul::pdu::{self, Pdu, UserIdentityType, UserVariableItem};

use crate::model::{
    AssociateAc, AssociateRq, CommandSummary, DatasetRef, DatasetStorage, DimseMessage, DimseOp,
    Direction, EventKind, NegotiatedContext, ProposedContext, RoleSelection, UserIdentity,
    UserInfo,
};
use crate::spill::Spill;

pub(crate) type Out = Vec<(SystemTime, Direction, EventKind)>;

const TAG_AFFECTED_SOP_CLASS: Tag = Tag(0x0000, 0x0002);
const TAG_REQUESTED_SOP_CLASS: Tag = Tag(0x0000, 0x0003);
const TAG_COMMAND_FIELD: Tag = Tag(0x0000, 0x0100);
const TAG_MESSAGE_ID: Tag = Tag(0x0000, 0x0110);
const TAG_MESSAGE_ID_RESPONDED_TO: Tag = Tag(0x0000, 0x0120);
const TAG_MOVE_DESTINATION: Tag = Tag(0x0000, 0x0600);
const TAG_PRIORITY: Tag = Tag(0x0000, 0x0700);
const TAG_DATA_SET_TYPE: Tag = Tag(0x0000, 0x0800);
const TAG_STATUS: Tag = Tag(0x0000, 0x0900);
const TAG_OFFENDING_ELEMENT: Tag = Tag(0x0000, 0x0901);
const TAG_ERROR_COMMENT: Tag = Tag(0x0000, 0x0902);
const TAG_ERROR_ID: Tag = Tag(0x0000, 0x0903);
const TAG_AFFECTED_SOP_INSTANCE: Tag = Tag(0x0000, 0x1000);
const TAG_REQUESTED_SOP_INSTANCE: Tag = Tag(0x0000, 0x1001);
const TAG_EVENT_TYPE_ID: Tag = Tag(0x0000, 0x1002);
const TAG_ACTION_TYPE_ID: Tag = Tag(0x0000, 0x1008);
const TAG_REMAINING: Tag = Tag(0x0000, 0x1020);
const TAG_COMPLETED: Tag = Tag(0x0000, 0x1021);
const TAG_FAILED: Tag = Tag(0x0000, 0x1022);
const TAG_WARNING: Tag = Tag(0x0000, 0x1023);
const TAG_MOVE_ORIGINATOR_AE: Tag = Tag(0x0000, 0x1030);
const TAG_MOVE_ORIGINATOR_MESSAGE_ID: Tag = Tag(0x0000, 0x1031);

/// Dataset attributes copied into [`DatasetRef::summary`].
pub(crate) const SUMMARY_TAGS: [Tag; 8] = [
    Tag(0x0008, 0x0052), // Query/Retrieve Level
    Tag(0x0008, 0x0060), // Modality
    Tag(0x0010, 0x0010), // Patient's Name
    Tag(0x0010, 0x0020), // Patient ID
    Tag(0x0020, 0x000D), // Study Instance UID
    Tag(0x0020, 0x000E), // Series Instance UID
    Tag(0x0008, 0x0018), // SOP Instance UID
    Tag(0x0008, 0x0058), // Failed SOP Instance UID List
];

const NO_DATASET: u16 = 0x0101;
const IMPLICIT_VR_LE: &str = "1.2.840.10008.1.2";
const EXPLICIT_VR_LE: &str = "1.2.840.10008.1.2.1";

/// Upper bound for any PDU (D6).
const MAX_PDU_BYTES: u32 = 64 << 20;
/// Upper bound for A-ASSOCIATE-RQ/AC.
const MAX_ASSOC_PDU_BYTES: u32 = 1 << 20;

#[derive(Default)]
struct Side {
    buf: Vec<u8>,
    /// Framing knows where the next PDU starts. False when joined mid-stream
    /// and after a gap or protocol error, until a plausible header is found.
    synced: bool,
    cmd: HashMap<u8, Vec<u8>>,
    data: HashMap<u8, Vec<u8>>,
    /// Commands waiting for their dataset, by presentation context.
    pending: HashMap<u8, PendingCmd>,
}

struct PendingCmd {
    bytes: Vec<u8>,
    parsed: ParsedCommand,
    ts: SystemTime,
}

#[derive(Clone)]
struct ParsedCommand {
    op: DimseOp,
    message_id: Option<u16>,
    responds_to: Option<u16>,
    status: Option<u16>,
    summary: CommandSummary,
    error: Option<String>,
}

pub(crate) struct DimseDissector {
    /// Indexed by [`Direction::index`] of the sender.
    sides: [Side; 2],
    proposed: Vec<ProposedContext>,
    /// Accepted presentation contexts: ID → transfer syntax UID.
    accepted: HashMap<u8, String>,
    /// Max PDU length the *receiver* announced, by sender direction.
    recv_max: [Option<u32>; 2],
}

impl DimseDissector {
    /// `synced`: the stream starts with an A-ASSOCIATE-RQ (normal case);
    /// otherwise it was joined mid-stream and framing must resync first.
    pub fn new(synced: bool) -> Self {
        let mut d = Self {
            sides: Default::default(),
            proposed: Vec::new(),
            accepted: HashMap::new(),
            recv_max: [None; 2],
        };
        for s in &mut d.sides {
            s.synced = synced;
        }
        d
    }

    pub fn on_data(
        &mut self,
        dir: Direction,
        ts: SystemTime,
        data: &[u8],
        spill: &mut Option<Spill>,
        out: &mut Out,
    ) {
        self.sides[dir.index()].buf.extend_from_slice(data);
        self.frame(dir, ts, spill, out);
    }

    /// Bytes of `dir` were lost: drop everything partial and resync.
    pub fn on_gap(&mut self, dir: Direction, ts: SystemTime, bytes_missing: u64, out: &mut Out) {
        let side = &mut self.sides[dir.index()];
        let mut discarded = side.buf.len() as u64;
        discarded += side
            .cmd
            .values()
            .chain(side.data.values())
            .map(|v| v.len() as u64)
            .sum::<u64>();
        side.buf.clear();
        side.cmd.clear();
        side.data.clear();
        side.synced = false;
        self.flush_pending(dir, "dataset lost in a capture gap", out);
        out.push((
            ts,
            dir,
            EventKind::Desync {
                bytes_missing,
                bytes_discarded: discarded,
            },
        ));
    }

    pub fn on_close(&mut self, ts: SystemTime, out: &mut Out) {
        for dir in [Direction::ClientToServer, Direction::ServerToClient] {
            self.flush_pending(dir, "connection ended before the dataset completed", out);
            let side = &mut self.sides[dir.index()];
            if side.synced && !side.buf.is_empty() {
                let message = format!("connection ended inside a PDU ({} bytes)", side.buf.len());
                out.push((ts, dir, EventKind::ProtocolError { message }));
            }
            side.buf.clear();
        }
    }

    fn flush_pending(&mut self, dir: Direction, why: &str, out: &mut Out) {
        let mut pending: Vec<(u8, PendingCmd)> = self.sides[dir.index()].pending.drain().collect();
        pending.sort_by_key(|(_, p)| p.ts);
        for (pc_id, p) in pending {
            let msg = self.message(
                pc_id,
                p.bytes,
                p.parsed,
                None,
                Some(why.to_string()),
                &mut None,
            );
            out.push((p.ts, dir, EventKind::Dimse(Box::new(msg))));
        }
    }

    fn pdata_limit(&self, dir: Direction) -> u32 {
        match self.recv_max[dir.index()] {
            Some(m) if m > 0 => MAX_PDU_BYTES.min(m.saturating_add(m.max(64 << 10))),
            _ => MAX_PDU_BYTES,
        }
    }

    fn frame(&mut self, dir: Direction, ts: SystemTime, spill: &mut Option<Spill>, out: &mut Out) {
        let i = dir.index();
        let mut pos = 0usize;
        loop {
            let limit = self.pdata_limit(dir);
            let side = &mut self.sides[i];
            if !side.synced {
                match scan(&side.buf[pos..], limit) {
                    Scan::Found(off) => {
                        pos += off;
                        side.synced = true;
                        if off > 0 {
                            log::debug!("trace: resynced after skipping {off} bytes");
                        }
                    }
                    Scan::NeedMore(off) => {
                        pos += off;
                        break;
                    }
                }
            }
            let buf = &side.buf[pos..];
            if buf.len() < 6 {
                break;
            }
            let len = u32::from_be_bytes([buf[2], buf[3], buf[4], buf[5]]);
            if !plausible_header(buf[0], buf[1], len, limit) {
                side.synced = false;
                pos += 1;
                let message = format!(
                    "invalid PDU header (type {:02X}H, reserved {:02X}H, length {len}); resyncing",
                    buf[0], buf[1]
                );
                out.push((ts, dir, EventKind::ProtocolError { message }));
                continue;
            }
            let total = 6 + len as usize;
            if buf.len() < total {
                break;
            }
            let pdu = buf[..total].to_vec();
            pos += total;
            self.handle_pdu(dir, ts, &pdu, spill, out);
        }
        self.sides[i].buf.drain(..pos);
    }

    fn handle_pdu(
        &mut self,
        dir: Direction,
        ts: SystemTime,
        pdu: &[u8],
        spill: &mut Option<Spill>,
        out: &mut Out,
    ) {
        let body = &pdu[6..];
        let b = |i: usize| body.get(i).copied().unwrap_or(0);
        let kind = match pdu[0] {
            0x01 => {
                let rq = decode_rq(pdu);
                self.proposed = rq.contexts.clone();
                self.recv_max[Direction::ServerToClient.index()] = rq.user.max_pdu_length;
                EventKind::AssociateRq(rq)
            }
            0x02 => {
                let ac = decode_ac(pdu, &self.proposed);
                self.accepted = ac
                    .contexts
                    .iter()
                    .filter_map(|c| Some((c.id, c.accepted_ts.clone()?)))
                    .collect();
                self.recv_max[Direction::ClientToServer.index()] = ac.user.max_pdu_length;
                EventKind::AssociateAc(ac)
            }
            0x03 => EventKind::AssociateRj {
                result: b(1),
                source: b(2),
                reason: b(3),
            },
            0x04 => {
                self.pdata(dir, ts, body, spill, out);
                return;
            }
            0x05 => EventKind::ReleaseRq,
            0x06 => EventKind::ReleaseRp,
            0x07 => EventKind::Abort {
                source: b(2),
                reason: b(3),
            },
            _ => return, // excluded by plausible_header
        };
        out.push((ts, dir, kind));
    }

    fn pdata(
        &mut self,
        dir: Direction,
        ts: SystemTime,
        body: &[u8],
        spill: &mut Option<Spill>,
        out: &mut Out,
    ) {
        let i = dir.index();
        let mut pos = 0usize;
        while pos + 6 <= body.len() {
            let item_len =
                u32::from_be_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]])
                    as usize;
            if item_len < 2 || pos + 4 + item_len > body.len() {
                let message = format!("malformed PDV item (length {item_len}) in P-DATA-TF");
                out.push((ts, dir, EventKind::ProtocolError { message }));
                return;
            }
            let pc_id = body[pos + 4];
            let ctrl = body[pos + 5];
            let payload = &body[pos + 6..pos + 4 + item_len];
            pos += 4 + item_len;
            let is_command = ctrl & 0x01 != 0;
            let is_last = ctrl & 0x02 != 0;
            let side = &mut self.sides[i];
            if is_command {
                side.cmd
                    .entry(pc_id)
                    .or_default()
                    .extend_from_slice(payload);
                if !is_last {
                    continue;
                }
                let bytes = side.cmd.remove(&pc_id).unwrap_or_default();
                let parsed = parse_command(&bytes);
                if parsed
                    .summary
                    .data_set_type
                    .is_some_and(|t| t != NO_DATASET)
                {
                    let previous = side.pending.insert(pc_id, PendingCmd { bytes, parsed, ts });
                    side.data.remove(&pc_id);
                    if let Some(p) = previous {
                        let why = Some("dataset never arrived".to_string());
                        let msg = self.message(pc_id, p.bytes, p.parsed, None, why, &mut None);
                        out.push((p.ts, dir, EventKind::Dimse(Box::new(msg))));
                    }
                } else {
                    let msg = self.message(pc_id, bytes, parsed, None, None, spill);
                    out.push((ts, dir, EventKind::Dimse(Box::new(msg))));
                }
            } else {
                side.data
                    .entry(pc_id)
                    .or_default()
                    .extend_from_slice(payload);
                if !is_last {
                    continue;
                }
                let data = side.data.remove(&pc_id).unwrap_or_default();
                match side.pending.remove(&pc_id) {
                    Some(p) => {
                        let msg = self.message(pc_id, p.bytes, p.parsed, Some(data), None, spill);
                        out.push((p.ts, dir, EventKind::Dimse(Box::new(msg))));
                    }
                    // Joined mid-stream or resynced inside a dataset.
                    None => log::debug!(
                        "trace: dataset on PC {pc_id} without a command ({} bytes)",
                        data.len()
                    ),
                }
            }
        }
    }

    fn message(
        &self,
        pc_id: u8,
        command_bytes: Vec<u8>,
        parsed: ParsedCommand,
        data: Option<Vec<u8>>,
        extra_error: Option<String>,
        spill: &mut Option<Spill>,
    ) -> DimseMessage {
        let negotiated = self.accepted.get(&pc_id).map(String::as_str);
        let ts_guessed = negotiated.is_none() && data.is_some();
        let dataset = data.map(|d| decode_dataset(d, negotiated, &parsed, spill));
        let parse_error = match (parsed.error, extra_error) {
            (Some(a), Some(b)) => Some(format!("{a}; {b}")),
            (a, b) => a.or(b),
        };
        DimseMessage {
            pc_id,
            op: parsed.op,
            message_id: parsed.message_id,
            responds_to: parsed.responds_to,
            status: parsed.status,
            command: parsed.summary,
            command_bytes: command_bytes.into(),
            dataset,
            ts_guessed,
            parse_error,
        }
    }
}

enum Scan {
    /// A plausible PDU header starts at this offset.
    Found(usize),
    /// Undecided; bytes before this offset can never start a PDU.
    NeedMore(usize),
}

fn scan(buf: &[u8], pdata_limit: u32) -> Scan {
    for i in 0..buf.len() {
        match strict_header(&buf[i..], pdata_limit) {
            Some(true) => return Scan::Found(i),
            Some(false) => {}
            None => return Scan::NeedMore(i),
        }
    }
    Scan::NeedMore(buf.len())
}

/// Header check while synced: known type, reserved byte 0, sane length (D6).
fn plausible_header(pdu_type: u8, reserved: u8, len: u32, pdata_limit: u32) -> bool {
    reserved == 0
        && match pdu_type {
            0x01 | 0x02 => len <= MAX_ASSOC_PDU_BYTES,
            0x04 => len <= pdata_limit,
            0x03 | 0x05..=0x07 => len <= 1024,
            _ => false,
        }
}

/// Header check while resyncing: also looks into the PDU body, since a
/// stray byte pattern must not be taken for a header. `None` = need more bytes.
fn strict_header(b: &[u8], pdata_limit: u32) -> Option<bool> {
    let pdu_type = *b.first()?;
    if !(0x01..=0x07).contains(&pdu_type) {
        return Some(false);
    }
    if *b.get(1)? != 0 {
        return Some(false);
    }
    let len = u32::from_be_bytes(b.get(2..6)?.try_into().ok()?);
    Some(match pdu_type {
        0x01 | 0x02 => {
            if !(68..=MAX_ASSOC_PDU_BYTES).contains(&len) {
                return Some(false);
            }
            let version = u16::from_be_bytes(b.get(6..8)?.try_into().ok()?);
            version & 1 == 1
        }
        0x04 => {
            if len < 6 || len > pdata_limit {
                return Some(false);
            }
            let pdv_len = u32::from_be_bytes(b.get(6..10)?.try_into().ok()?);
            let pc_id = *b.get(10)?;
            let ctrl = *b.get(11)?;
            (2..=len - 4).contains(&pdv_len) && pc_id % 2 == 1 && ctrl <= 3
        }
        _ => {
            if len != 4 {
                return Some(false);
            }
            let body = b.get(6..10)?;
            match pdu_type {
                0x03 => matches!(body[1], 1 | 2) && matches!(body[2], 1..=3),
                0x07 => body[0] == 0 && body[1] == 0 && matches!(body[2], 0 | 2),
                _ => body == [0, 0, 0, 0],
            }
        }
    })
}

fn transfer_syntax(uid: &str) -> Option<&'static TransferSyntax> {
    TransferSyntaxRegistry.get(uid.trim_end_matches(['\0', ' ']))
}

fn trim_uid(s: &str) -> String {
    s.trim_matches(['\0', ' ']).to_string()
}

pub(crate) fn obj_str(obj: &InMemDicomObject, tag: Tag) -> Option<String> {
    let s = obj.get(tag)?.to_str().ok()?;
    let s = s.trim_matches(['\0', ' ']);
    (!s.is_empty()).then(|| s.to_string())
}

fn obj_u16(obj: &InMemDicomObject, tag: Tag) -> Option<u16> {
    obj.get(tag)?.to_int::<u16>().ok()
}

/// Reads one US element of an Implicit VR LE command set without a parser,
/// for when `dicom-object` refuses the command.
fn scan_command_u16(bytes: &[u8], element: u16) -> Option<u16> {
    let mut pos = 0usize;
    while pos + 8 <= bytes.len() {
        let group = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
        let elem = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
        let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        if group != 0 {
            return None;
        }
        let value = bytes.get(pos + 8..pos + 8 + len)?;
        if elem == element && len == 2 {
            return Some(u16::from_le_bytes([value[0], value[1]]));
        }
        pos += 8 + len;
    }
    None
}

fn parse_command(bytes: &[u8]) -> ParsedCommand {
    let implicit = transfer_syntax(IMPLICIT_VR_LE).expect("implicit VR LE is always registered");
    match InMemDicomObject::read_dataset_with_ts(bytes, implicit) {
        Ok(obj) => {
            let offending_elements = match obj.get(TAG_OFFENDING_ELEMENT).map(|e| e.value()) {
                Some(Value::Primitive(PrimitiveValue::Tags(t))) => t.to_vec(),
                _ => Vec::new(),
            };
            let summary = CommandSummary {
                affected_sop_class: obj_str(&obj, TAG_AFFECTED_SOP_CLASS),
                requested_sop_class: obj_str(&obj, TAG_REQUESTED_SOP_CLASS),
                affected_sop_instance: obj_str(&obj, TAG_AFFECTED_SOP_INSTANCE),
                requested_sop_instance: obj_str(&obj, TAG_REQUESTED_SOP_INSTANCE),
                priority: obj_u16(&obj, TAG_PRIORITY),
                move_destination: obj_str(&obj, TAG_MOVE_DESTINATION),
                data_set_type: obj_u16(&obj, TAG_DATA_SET_TYPE),
                error_comment: obj_str(&obj, TAG_ERROR_COMMENT),
                offending_elements,
                error_id: obj_u16(&obj, TAG_ERROR_ID),
                remaining: obj_u16(&obj, TAG_REMAINING),
                completed: obj_u16(&obj, TAG_COMPLETED),
                failed: obj_u16(&obj, TAG_FAILED),
                warning: obj_u16(&obj, TAG_WARNING),
                move_originator_ae: obj_str(&obj, TAG_MOVE_ORIGINATOR_AE),
                move_originator_message_id: obj_u16(&obj, TAG_MOVE_ORIGINATOR_MESSAGE_ID),
                event_type_id: obj_u16(&obj, TAG_EVENT_TYPE_ID),
                action_type_id: obj_u16(&obj, TAG_ACTION_TYPE_ID),
            };
            let field = obj_u16(&obj, TAG_COMMAND_FIELD);
            ParsedCommand {
                op: DimseOp::from_command_field(field.unwrap_or(0)),
                message_id: obj_u16(&obj, TAG_MESSAGE_ID),
                responds_to: obj_u16(&obj, TAG_MESSAGE_ID_RESPONDED_TO),
                status: obj_u16(&obj, TAG_STATUS),
                summary,
                error: field
                    .is_none()
                    .then(|| "command set has no Command Field (0000,0100)".to_string()),
            }
        }
        Err(e) => {
            log::debug!("trace: command set did not parse: {e}");
            let summary = CommandSummary {
                data_set_type: scan_command_u16(bytes, 0x0800),
                ..Default::default()
            };
            ParsedCommand {
                op: DimseOp::from_command_field(scan_command_u16(bytes, 0x0100).unwrap_or(0)),
                message_id: scan_command_u16(bytes, 0x0110),
                responds_to: scan_command_u16(bytes, 0x0120),
                status: scan_command_u16(bytes, 0x0900),
                summary,
                error: Some(format!("command set did not parse: {e}")),
            }
        }
    }
}

/// Parses a dataset with the negotiated transfer syntax, or — joined
/// mid-stream — with Explicit then Implicit VR LE. The bytes are kept even
/// when parsing fails; C-STORE instances go to the spill directory.
fn decode_dataset(
    bytes: Vec<u8>,
    negotiated: Option<&str>,
    cmd: &ParsedCommand,
    spill: &mut Option<Spill>,
) -> DatasetRef {
    let parse = |uid: &str| -> Result<InMemDicomObject, String> {
        let ts = transfer_syntax(uid).ok_or_else(|| format!("unknown transfer syntax {uid}"))?;
        InMemDicomObject::read_dataset_with_ts(&bytes[..], ts).map_err(|e| e.to_string())
    };
    let (ts_uid, parsed) = match negotiated {
        Some(uid) => (trim_uid(uid), parse(uid)),
        None => match parse(EXPLICIT_VR_LE) {
            Ok(obj) => (EXPLICIT_VR_LE.to_string(), Ok(obj)),
            Err(explicit_err) => match parse(IMPLICIT_VR_LE) {
                Ok(obj) => (IMPLICIT_VR_LE.to_string(), Ok(obj)),
                Err(implicit_err) => (
                    IMPLICIT_VR_LE.to_string(),
                    Err(format!(
                        "explicit VR LE: {explicit_err}; implicit VR LE: {implicit_err}"
                    )),
                ),
            },
        },
    };
    let (summary, parse_error) = match &parsed {
        Ok(obj) => (
            SUMMARY_TAGS
                .iter()
                .filter_map(|&t| Some((t, obj_str(obj, t)?)))
                .collect(),
            None,
        ),
        Err(e) => (Vec::new(), Some(e.clone())),
    };
    let len = bytes.len() as u64;
    let mut storage = None;
    if cmd.op == DimseOp::CStoreRq
        && let Some(spill) = spill
    {
        let class = cmd.summary.affected_sop_class.as_deref().unwrap_or("");
        let instance = cmd.summary.affected_sop_instance.as_deref().unwrap_or("");
        match spill.write(class, instance, &ts_uid, &bytes) {
            Ok(path) => storage = Some(DatasetStorage::Spilled(path)),
            Err(e) => {
                log::warn!("trace: could not spill instance {instance}: {e}; keeping it in memory")
            }
        }
    }
    DatasetRef {
        storage: storage.unwrap_or_else(|| DatasetStorage::InMemory(Arc::from(bytes))),
        transfer_syntax: ts_uid,
        len,
        summary,
        parse_error,
    }
}

fn user_info(items: &[UserVariableItem]) -> UserInfo {
    let mut u = UserInfo::default();
    for item in items {
        match item {
            UserVariableItem::MaxLength(v) => u.max_pdu_length = Some(*v),
            UserVariableItem::ImplementationClassUID(s) => {
                u.implementation_class_uid = Some(trim_uid(s))
            }
            UserVariableItem::ImplementationVersionName(s) => {
                u.implementation_version_name = Some(s.trim().to_string())
            }
            UserVariableItem::SopClassExtendedNegotiationSubItem(uid, data) => {
                u.extended_negotiation.push((trim_uid(uid), data.clone()))
            }
            UserVariableItem::ScuScpRoleSelectionSubItem(uid, roles) => {
                u.roles.push(RoleSelection {
                    sop_class: trim_uid(uid),
                    scu: roles.scu,
                    scp: roles.scp,
                })
            }
            UserVariableItem::UserIdentityItem(id) => {
                let kind = match id.identity_type() {
                    UserIdentityType::Username => 1,
                    UserIdentityType::UsernamePassword => 2,
                    UserIdentityType::KerberosServiceTicket => 3,
                    UserIdentityType::SamlAssertion => 4,
                    UserIdentityType::Jwt => 5,
                    _ => 0,
                };
                u.user_identity = Some(UserIdentity {
                    kind,
                    positive_response_requested: id.positive_response_requested(),
                    primary: id.primary_field(),
                    secondary: id.secondary_field(),
                });
            }
            UserVariableItem::Unknown(ty, data) => apply_raw_user_item(&mut u, *ty, data),
        }
    }
    u
}

/// User-information sub-items `dicom-ul` leaves undecoded, and all of them
/// in the lenient walk.
fn apply_raw_user_item(u: &mut UserInfo, ty: u8, data: &[u8]) {
    let be16 = |i: usize| data.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    match ty {
        0x51 if data.len() >= 4 => {
            u.max_pdu_length = Some(u32::from_be_bytes([data[0], data[1], data[2], data[3]]))
        }
        0x52 => u.implementation_class_uid = Some(trim_uid(&String::from_utf8_lossy(data))),
        0x55 => {
            u.implementation_version_name = Some(String::from_utf8_lossy(data).trim().to_string())
        }
        0x53 if data.len() >= 4 => u.async_ops = be16(0).zip(be16(2)),
        0x59 => u.user_identity_response = Some(data.get(2..).unwrap_or_default().to_vec()),
        _ => u.unknown.push((ty, data.to_vec())),
    }
}

fn decode_rq(pdu: &[u8]) -> AssociateRq {
    match pdu::read_pdu(pdu, pdu::MAXIMUM_PDU_SIZE, false) {
        Ok(Some(Pdu::AssociationRQ(rq))) => AssociateRq {
            calling_ae: rq.calling_ae_title,
            called_ae: rq.called_ae_title,
            protocol_version: rq.protocol_version,
            application_context: trim_uid(&rq.application_context_name),
            contexts: rq
                .presentation_contexts
                .into_iter()
                .map(|pc| ProposedContext {
                    id: pc.id,
                    abstract_syntax: trim_uid(&pc.abstract_syntax),
                    transfer_syntaxes: pc.transfer_syntaxes.iter().map(|t| trim_uid(t)).collect(),
                })
                .collect(),
            user: user_info(&rq.user_variables),
            lenient_note: None,
        },
        other => {
            let note = describe_refusal(other);
            log::debug!("trace: A-ASSOCIATE-RQ via lenient walk: {note}");
            let w = LenientWalk::new(pdu);
            AssociateRq {
                calling_ae: w.calling_ae.clone(),
                called_ae: w.called_ae.clone(),
                protocol_version: w.protocol_version,
                application_context: w.application_context.clone(),
                contexts: w.proposed.clone(),
                user: w.user,
                lenient_note: Some(note),
            }
        }
    }
}

fn decode_ac(pdu: &[u8], proposed: &[ProposedContext]) -> AssociateAc {
    let (mut ac, results) = match pdu::read_pdu(pdu, pdu::MAXIMUM_PDU_SIZE, false) {
        Ok(Some(Pdu::AssociationAC(ac))) => (
            AssociateAc {
                calling_ae: ac.calling_ae_title,
                called_ae: ac.called_ae_title,
                protocol_version: ac.protocol_version,
                application_context: trim_uid(&ac.application_context_name),
                contexts: Vec::new(),
                user: user_info(&ac.user_variables),
                lenient_note: None,
            },
            ac.presentation_contexts
                .into_iter()
                .map(|pc| (pc.id, pc.reason as u8, trim_uid(&pc.transfer_syntax)))
                .collect::<Vec<_>>(),
        ),
        other => {
            let note = describe_refusal(other);
            log::debug!("trace: A-ASSOCIATE-AC via lenient walk: {note}");
            let w = LenientWalk::new(pdu);
            (
                AssociateAc {
                    calling_ae: w.calling_ae,
                    called_ae: w.called_ae,
                    protocol_version: w.protocol_version,
                    application_context: w.application_context,
                    contexts: Vec::new(),
                    user: w.user,
                    lenient_note: Some(note),
                },
                w.results,
            )
        }
    };
    ac.contexts = results
        .into_iter()
        .map(|(id, result, ts)| {
            let rq = proposed.iter().find(|p| p.id == id);
            NegotiatedContext {
                id,
                abstract_syntax: rq.map(|p| p.abstract_syntax.clone()).unwrap_or_default(),
                proposed_ts: rq.map(|p| p.transfer_syntaxes.clone()).unwrap_or_default(),
                result,
                accepted_ts: (result == 0).then_some(ts),
            }
        })
        .collect();
    ac
}

fn describe_refusal(r: Result<Option<Pdu>, pdu::ReadError>) -> String {
    match r {
        Err(e) => format!("dicom-ul refused the PDU ({e}); decoded leniently"),
        Ok(None) => "dicom-ul found the PDU incomplete; decoded leniently".to_string(),
        Ok(Some(p)) => format!(
            "dicom-ul decoded an unexpected {}; decoded leniently",
            p.short_description()
        ),
    }
}

/// Hand-written item walk over an A-ASSOCIATE-RQ/AC that tolerates unknown
/// items, bad lengths and non-ASCII AE titles (plan-65 R1).
#[derive(Default)]
struct LenientWalk {
    protocol_version: u16,
    called_ae: String,
    calling_ae: String,
    application_context: String,
    proposed: Vec<ProposedContext>,
    /// (ID, result, transfer syntax)
    results: Vec<(u8, u8, String)>,
    user: UserInfo,
}

/// (item type, value) pairs of a variable-item list with 2-byte lengths.
fn items(mut data: &[u8]) -> Vec<(u8, &[u8])> {
    let mut v = Vec::new();
    while data.len() >= 4 {
        let ty = data[0];
        let len = (u16::from_be_bytes([data[2], data[3]]) as usize).min(data.len() - 4);
        v.push((ty, &data[4..4 + len]));
        data = &data[4 + len..];
    }
    v
}

impl LenientWalk {
    fn new(pdu: &[u8]) -> Self {
        let mut w = Self::default();
        let Some(body) = pdu.get(6..).filter(|b| b.len() >= 68) else {
            return w;
        };
        let ae = |b: &[u8]| {
            String::from_utf8_lossy(b)
                .trim_matches([' ', '\0'])
                .to_string()
        };
        let text = |b: &[u8]| trim_uid(&String::from_utf8_lossy(b));
        w.protocol_version = u16::from_be_bytes([body[0], body[1]]);
        w.called_ae = ae(&body[4..20]);
        w.calling_ae = ae(&body[20..36]);
        for (ty, value) in items(&body[68..]) {
            match ty {
                0x10 => w.application_context = text(value),
                0x20 | 0x21 if value.len() >= 4 => {
                    let id = value[0];
                    let mut abstract_syntax = String::new();
                    let mut tss = Vec::new();
                    for (sub, v) in items(&value[4..]) {
                        match sub {
                            0x30 => abstract_syntax = text(v),
                            0x40 => tss.push(text(v)),
                            _ => {}
                        }
                    }
                    if ty == 0x20 {
                        w.proposed.push(ProposedContext {
                            id,
                            abstract_syntax,
                            transfer_syntaxes: tss,
                        });
                    } else {
                        w.results
                            .push((id, value[2], tss.into_iter().next().unwrap_or_default()));
                    }
                }
                0x50 => {
                    for (sub, v) in items(value) {
                        apply_raw_user_item(&mut w.user, sub, v);
                    }
                }
                _ => {}
            }
        }
        w
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_header_rejects_stray_pdata() {
        // 04 00 + huge length: plausible type, absurd length.
        assert_eq!(
            strict_header(
                &[4, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 2, 1, 3],
                MAX_PDU_BYTES
            ),
            Some(false)
        );
        // Valid P-DATA start: len 8, PDV len 4, PC 1, ctrl 3.
        assert_eq!(
            strict_header(&[4, 0, 0, 0, 0, 8, 0, 0, 0, 4, 1, 3], MAX_PDU_BYTES),
            Some(true)
        );
        // Even PC ID is impossible.
        assert_eq!(
            strict_header(&[4, 0, 0, 0, 0, 8, 0, 0, 0, 4, 2, 3], MAX_PDU_BYTES),
            Some(false)
        );
        assert_eq!(strict_header(&[4, 0, 0], MAX_PDU_BYTES), None);
        // A-RELEASE-RQ
        assert_eq!(
            strict_header(&[5, 0, 0, 0, 0, 4, 0, 0, 0, 0], MAX_PDU_BYTES),
            Some(true)
        );
        assert_eq!(
            strict_header(&[5, 0, 0, 0, 0, 4, 0, 9, 0, 0], MAX_PDU_BYTES),
            Some(false)
        );
    }

    #[test]
    fn command_scanner() {
        // (0000,0100) US 0030H, (0000,0110) US 7
        let bytes = [
            0, 0, 0, 1, 2, 0, 0, 0, 0x30, 0, 0, 0, 0x10, 1, 2, 0, 0, 0, 7, 0,
        ];
        assert_eq!(scan_command_u16(&bytes, 0x0100), Some(0x30));
        assert_eq!(scan_command_u16(&bytes, 0x0110), Some(7));
        assert_eq!(scan_command_u16(&bytes, 0x0900), None);
    }
}
