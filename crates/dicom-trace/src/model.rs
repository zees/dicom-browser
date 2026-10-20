//! The decoded-traffic model shared by the pipeline, the store and the UI.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use dicom_core::Tag;
use dicom_encoding::TransferSyntaxIndex as _;
use dicom_object::meta::FileMetaTableBuilder;
use dicom_object::{FileDicomObject, InMemDicomObject};
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;

/// One TCP connection, numbered by the pipeline in the order it was first seen.
/// A DICOM association lives on exactly one TCP connection, so this is also
/// the association's identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnectionId(pub u64);

/// Index into [`crate::TraceStore::events`], assigned by the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EventId(pub u64);

impl EventId {
    /// Placeholder carried by events until the store numbers them.
    pub const UNASSIGNED: EventId = EventId(u64::MAX);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    ClientToServer,
    ServerToClient,
}

impl Direction {
    pub fn reversed(self) -> Self {
        match self {
            Direction::ClientToServer => Direction::ServerToClient,
            Direction::ServerToClient => Direction::ClientToServer,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Direction::ClientToServer => 0,
            Direction::ServerToClient => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// FIN seen in both directions.
    Fin,
    Rst,
    /// No packet for the idle timeout (packet time).
    Idle,
    /// A new SYN reused the 4-tuple.
    Reused,
    /// The capture ended while the connection was open.
    EndOfCapture,
}

/// What a decoded connection carries (plan-65 §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    /// DICOM upper layer: one association.
    Dimse,
    /// Plain HTTP/1.x: DICOMweb or other requests.
    Http,
}

/// Transport-level facts about a connection, sent by the pipeline whenever
/// they change. The store keeps the latest snapshot.
#[derive(Debug, Clone)]
pub struct ConnectionMeta {
    pub id: ConnectionId,
    pub protocol: Protocol,
    pub client: SocketAddr,
    pub server: SocketAddr,
    /// Neither a SYN nor an A-ASSOCIATE-RQ told who the client is; the roles
    /// come from the configured DICOM ports or are arbitrary.
    pub roles_guessed: bool,
    /// The capture started after the connection was opened.
    pub joined_mid_stream: bool,
    pub opened_at: SystemTime,
    pub closed: Option<(SystemTime, CloseReason)>,
    pub gaps: u32,
    pub bytes_missing: u64,
    /// Payload bytes, indexed by [`Direction::index`].
    pub bytes: [u64; 2],
}

#[derive(Debug, Clone)]
pub struct TraceEvent {
    pub id: EventId,
    pub ts: SystemTime,
    pub connection: ConnectionId,
    pub direction: Direction,
    pub kind: EventKind,
}

#[derive(Debug, Clone)]
pub enum EventKind {
    AssociateRq(AssociateRq),
    AssociateAc(AssociateAc),
    AssociateRj {
        result: u8,
        source: u8,
        reason: u8,
    },
    ReleaseRq,
    ReleaseRp,
    Abort {
        source: u8,
        reason: u8,
    },
    Dimse(Box<DimseMessage>),
    /// Bytes of this direction were lost in the capture; decoding of the
    /// direction restarts at the next plausible PDU header.
    Desync {
        bytes_missing: u64,
        /// Already-received bytes of a PDU that could not be completed.
        bytes_discarded: u64,
    },
    /// The peer sent something that is not a valid PDU at a point where one
    /// was expected; decoding rescans for the next plausible header.
    ProtocolError {
        message: String,
    },
    /// An HTTP request (plan-65 §4.6). Emitted once complete; the event
    /// time is when its first byte arrived.
    HttpRequest(Box<HttpRequest>),
    /// An HTTP response, likewise.
    HttpResponse(Box<HttpResponse>),
}

#[derive(Debug, Clone, Default)]
pub struct AssociateRq {
    pub calling_ae: String,
    pub called_ae: String,
    pub protocol_version: u16,
    pub application_context: String,
    pub contexts: Vec<ProposedContext>,
    pub user: UserInfo,
    /// Set when `dicom-ul` refused the PDU and the lenient item walk decoded it.
    pub lenient_note: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AssociateAc {
    pub calling_ae: String,
    pub called_ae: String,
    pub protocol_version: u16,
    pub application_context: String,
    /// Joined with the A-ASSOCIATE-RQ by presentation context ID.
    pub contexts: Vec<NegotiatedContext>,
    pub user: UserInfo,
    pub lenient_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedContext {
    pub id: u8,
    pub abstract_syntax: String,
    pub transfer_syntaxes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegotiatedContext {
    pub id: u8,
    /// Empty when the A-ASSOCIATE-RQ was not captured.
    pub abstract_syntax: String,
    pub proposed_ts: Vec<String>,
    /// PS3.8 Table 9-18: 0 acceptance, 1 user rejection, 2 no reason,
    /// 3 abstract syntax not supported, 4 transfer syntaxes not supported.
    pub result: u8,
    /// Only for accepted contexts.
    pub accepted_ts: Option<String>,
}

impl NegotiatedContext {
    pub fn accepted(&self) -> bool {
        self.result == 0
    }
}

#[derive(Debug, Clone, Default)]
pub struct UserInfo {
    pub max_pdu_length: Option<u32>,
    pub implementation_class_uid: Option<String>,
    pub implementation_version_name: Option<String>,
    /// (max operations invoked, max operations performed)
    pub async_ops: Option<(u16, u16)>,
    pub roles: Vec<RoleSelection>,
    pub user_identity: Option<UserIdentity>,
    /// User identity server response (A-ASSOCIATE-AC, sub-item 59H).
    pub user_identity_response: Option<Vec<u8>>,
    pub extended_negotiation: Vec<(String, Vec<u8>)>,
    /// Sub-items this decoder does not interpret: (item type, value).
    pub unknown: Vec<(u8, Vec<u8>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleSelection {
    pub sop_class: String,
    pub scu: bool,
    pub scp: bool,
}

/// The values are credentials: the UI masks them unless asked to reveal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserIdentity {
    /// PS3.7 Table D.3-14: 1 username, 2 username+passcode, 3 Kerberos,
    /// 4 SAML, 5 JWT.
    pub kind: u8,
    pub positive_response_requested: bool,
    pub primary: Vec<u8>,
    pub secondary: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct DimseMessage {
    pub pc_id: u8,
    pub op: DimseOp,
    pub message_id: Option<u16>,
    /// Message ID Being Responded To (0000,0120).
    pub responds_to: Option<u16>,
    pub status: Option<u16>,
    pub command: CommandSummary,
    /// The raw command set (Implicit VR Little Endian).
    pub command_bytes: Arc<[u8]>,
    pub dataset: Option<DatasetRef>,
    /// The transfer syntax was not negotiated in the capture and was guessed.
    pub ts_guessed: bool,
    pub parse_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CommandSummary {
    pub affected_sop_class: Option<String>,
    pub requested_sop_class: Option<String>,
    pub affected_sop_instance: Option<String>,
    pub requested_sop_instance: Option<String>,
    pub priority: Option<u16>,
    pub move_destination: Option<String>,
    /// Command Data Set Type (0000,0800); 0101H means "no dataset".
    pub data_set_type: Option<u16>,
    pub error_comment: Option<String>,
    pub offending_elements: Vec<Tag>,
    pub error_id: Option<u16>,
    pub remaining: Option<u16>,
    pub completed: Option<u16>,
    pub failed: Option<u16>,
    pub warning: Option<u16>,
    pub move_originator_ae: Option<String>,
    pub move_originator_message_id: Option<u16>,
    pub event_type_id: Option<u16>,
    pub action_type_id: Option<u16>,
}

impl CommandSummary {
    pub fn sop_class(&self) -> Option<&str> {
        self.affected_sop_class
            .as_deref()
            .or(self.requested_sop_class.as_deref())
    }

    pub fn sop_instance(&self) -> Option<&str> {
        self.affected_sop_instance
            .as_deref()
            .or(self.requested_sop_instance.as_deref())
    }
}

#[derive(Debug, Clone)]
pub struct DatasetRef {
    pub storage: DatasetStorage,
    pub transfer_syntax: String,
    /// Length of the encoded dataset in bytes.
    pub len: u64,
    /// A few identifying attributes, for tables and filters.
    pub summary: Vec<(Tag, String)>,
    /// The dataset did not parse; its bytes are kept regardless.
    pub parse_error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum DatasetStorage {
    /// The encoded dataset, in `transfer_syntax`.
    InMemory(Arc<[u8]>),
    /// A DICOM Part-10 file (preamble, file meta, the dataset as captured).
    Spilled(PathBuf),
}

impl DatasetRef {
    /// Parses the dataset (reads the spill file for C-STORE instances).
    pub fn load(&self) -> Result<InMemDicomObject, String> {
        match &self.storage {
            DatasetStorage::InMemory(bytes) => {
                let ts = TransferSyntaxRegistry
                    .get(&self.transfer_syntax)
                    .ok_or_else(|| format!("unknown transfer syntax {}", self.transfer_syntax))?;
                InMemDicomObject::read_dataset_with_ts(&bytes[..], ts).map_err(|e| e.to_string())
            }
            DatasetStorage::Spilled(path) => dicom_object::open_file(path)
                .map(|f| f.into_inner())
                .map_err(|e| e.to_string()),
        }
    }

    /// Parses the dataset as a file object, for consumers that need a file
    /// meta group (pixel decoding needs the transfer syntax). The spill file
    /// is read as is; otherwise the meta is built from the transfer syntax
    /// and the SOP UIDs (the dataset's own, else the command's `sop_class` /
    /// `sop_instance`).
    pub fn load_file(
        &self,
        sop_class: Option<&str>,
        sop_instance: Option<&str>,
    ) -> Result<FileDicomObject<InMemDicomObject>, String> {
        if let DatasetStorage::Spilled(path) = &self.storage {
            return dicom_object::open_file(path).map_err(|e| e.to_string());
        }
        let mut meta = FileMetaTableBuilder::new().transfer_syntax(self.transfer_syntax.as_str());
        if let Some(c) = sop_class {
            meta = meta.media_storage_sop_class_uid(c);
        }
        if let Some(i) = sop_instance {
            meta = meta.media_storage_sop_instance_uid(i);
        }
        self.load()?.with_meta(meta).map_err(|e| e.to_string())
    }
}

impl DimseMessage {
    /// Parses the command set (always Implicit VR Little Endian).
    pub fn command_object(&self) -> Result<InMemDicomObject, String> {
        let ts = TransferSyntaxRegistry
            .get("1.2.840.10008.1.2")
            .expect("implicit VR LE is always registered");
        InMemDicomObject::read_dataset_with_ts(&self.command_bytes[..], ts)
            .map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DimseOp {
    CStoreRq,
    CStoreRsp,
    CGetRq,
    CGetRsp,
    CFindRq,
    CFindRsp,
    CMoveRq,
    CMoveRsp,
    CEchoRq,
    CEchoRsp,
    CCancelRq,
    NEventReportRq,
    NEventReportRsp,
    NGetRq,
    NGetRsp,
    NSetRq,
    NSetRsp,
    NActionRq,
    NActionRsp,
    NCreateRq,
    NCreateRsp,
    NDeleteRq,
    NDeleteRsp,
    Other(u16),
}

impl DimseOp {
    pub fn from_command_field(v: u16) -> Self {
        use DimseOp::*;
        match v {
            0x0001 => CStoreRq,
            0x8001 => CStoreRsp,
            0x0010 => CGetRq,
            0x8010 => CGetRsp,
            0x0020 => CFindRq,
            0x8020 => CFindRsp,
            0x0021 => CMoveRq,
            0x8021 => CMoveRsp,
            0x0030 => CEchoRq,
            0x8030 => CEchoRsp,
            0x0FFF => CCancelRq,
            0x0100 => NEventReportRq,
            0x8100 => NEventReportRsp,
            0x0110 => NGetRq,
            0x8110 => NGetRsp,
            0x0120 => NSetRq,
            0x8120 => NSetRsp,
            0x0130 => NActionRq,
            0x8130 => NActionRsp,
            0x0140 => NCreateRq,
            0x8140 => NCreateRsp,
            0x0150 => NDeleteRq,
            0x8150 => NDeleteRsp,
            other => Other(other),
        }
    }

    pub fn command_field(self) -> u16 {
        use DimseOp::*;
        match self {
            CStoreRq => 0x0001,
            CStoreRsp => 0x8001,
            CGetRq => 0x0010,
            CGetRsp => 0x8010,
            CFindRq => 0x0020,
            CFindRsp => 0x8020,
            CMoveRq => 0x0021,
            CMoveRsp => 0x8021,
            CEchoRq => 0x0030,
            CEchoRsp => 0x8030,
            CCancelRq => 0x0FFF,
            NEventReportRq => 0x0100,
            NEventReportRsp => 0x8100,
            NGetRq => 0x0110,
            NGetRsp => 0x8110,
            NSetRq => 0x0120,
            NSetRsp => 0x8120,
            NActionRq => 0x0130,
            NActionRsp => 0x8130,
            NCreateRq => 0x0140,
            NCreateRsp => 0x8140,
            NDeleteRq => 0x0150,
            NDeleteRsp => 0x8150,
            Other(v) => v,
        }
    }

    /// Responses have bit 15 of the command field set (PS3.7 E.1).
    /// C-CANCEL is neither request nor response; it is reported as a request.
    pub fn is_response(self) -> bool {
        self.command_field() & 0x8000 != 0
    }

    /// The request a response answers (identity for requests).
    pub fn request(self) -> Self {
        if self.is_response() {
            Self::from_command_field(self.command_field() & 0x7FFF)
        } else {
            self
        }
    }

    pub fn name(self) -> String {
        use DimseOp::*;
        let s = match self {
            CStoreRq => "C-STORE-RQ",
            CStoreRsp => "C-STORE-RSP",
            CGetRq => "C-GET-RQ",
            CGetRsp => "C-GET-RSP",
            CFindRq => "C-FIND-RQ",
            CFindRsp => "C-FIND-RSP",
            CMoveRq => "C-MOVE-RQ",
            CMoveRsp => "C-MOVE-RSP",
            CEchoRq => "C-ECHO-RQ",
            CEchoRsp => "C-ECHO-RSP",
            CCancelRq => "C-CANCEL-RQ",
            NEventReportRq => "N-EVENT-REPORT-RQ",
            NEventReportRsp => "N-EVENT-REPORT-RSP",
            NGetRq => "N-GET-RQ",
            NGetRsp => "N-GET-RSP",
            NSetRq => "N-SET-RQ",
            NSetRsp => "N-SET-RSP",
            NActionRq => "N-ACTION-RQ",
            NActionRsp => "N-ACTION-RSP",
            NCreateRq => "N-CREATE-RQ",
            NCreateRsp => "N-CREATE-RSP",
            NDeleteRq => "N-DELETE-RQ",
            NDeleteRsp => "N-DELETE-RSP",
            Other(v) => return format!("command {v:04X}H"),
        };
        s.to_string()
    }
}

/// What the pipeline hands to the store: everything decoded since the last
/// batch, plus the current pipeline counters.
#[derive(Debug, Clone, Default)]
pub struct EventBatch {
    /// Connections that are new or changed since the previous batch.
    pub connections: Vec<ConnectionMeta>,
    pub events: Vec<TraceEvent>,
    /// Cumulative counters (a snapshot, not a delta).
    pub stats: PipelineStats,
    /// The source is exhausted (end of file) or the session was stopped.
    pub finished: bool,
    /// The source failed; `finished` is set too.
    pub error: Option<String>,
}

/// Cumulative counters of the pipeline.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PipelineStats {
    pub packets: u64,
    pub bytes: u64,
    /// Packets that are not TCP over IPv4/IPv6 or could not be sliced.
    pub non_tcp_packets: u64,
    /// Packets lost before they reached the pipeline (live capture: our
    /// channel plus kernel/interface drops). Always 0 for files.
    pub dropped_packets: u64,
    /// Raw packet bytes recorded to disk for a later export (live capture).
    pub recorded_bytes: u64,
    pub tcp_streams: u64,
    pub dimse_streams: u64,
    pub http_streams: u64,
    pub tls_streams: u64,
    pub ignored_streams: u64,
    pub gaps: u64,
    pub bytes_missing: u64,
}

// ---------------------------------------------------------------------------
// HTTP / DICOMweb (plan-65 §4.6)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct HttpRequest {
    /// Position of the request on its connection, from 0. The response
    /// with the same number answers it (HTTP/1.1 keeps the order).
    pub seq: u32,
    pub method: String,
    /// The request target as sent: path and query.
    pub target: String,
    /// `HTTP/1.1`.
    pub version: String,
    /// In the order sent. Credentials (`Authorization`, `Cookie`) are kept;
    /// the UI masks them ([`crate::describe::is_credential_header`]).
    pub headers: Vec<(String, String)>,
    pub service: WebService,
    /// The UIDs in the request path.
    pub resource: WebResource,
    pub body: HttpBody,
    /// When the last byte arrived.
    pub completed: SystemTime,
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    /// The request this answers; `None` when it is not in the capture.
    pub seq: Option<u32>,
    pub status: u16,
    pub reason: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
    /// The request's service; [`WebService::Other`] without a request.
    pub service: WebService,
    pub body: HttpBody,
    /// When the last byte arrived.
    pub completed: SystemTime,
    /// STOW-RS: the per-instance outcome decoded from the body.
    pub stow: Option<StowOutcome>,
}

impl HttpResponse {
    /// A 1xx response; the final one follows on the same request.
    pub fn is_interim(&self) -> bool {
        (100..200).contains(&self.status)
    }
}

/// First value of a header, by case-insensitive name.
pub fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// A message body, after chunked framing and content coding were undone.
#[derive(Debug, Clone, Default)]
pub struct HttpBody {
    /// The `Content-Type` header as sent.
    pub content_type: Option<String>,
    /// `Content-Encoding` (and transfer codings other than `chunked`).
    pub content_encoding: Option<String>,
    /// Bytes as transferred, without chunk framing.
    pub wire_len: u64,
    /// Bytes after content decoding.
    pub len: u64,
    pub content: BodyContent,
    /// Incomplete (capture gap, connection closed) or not decodable.
    pub problem: Option<String>,
    /// Studies the body names (DICOM JSON datasets, instances), with the
    /// patient where it says, for labelling the trace by study.
    pub studies: Vec<StudySeen>,
}

/// A study a body names, as far as it tells.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StudySeen {
    pub study_uid: String,
    pub patient_name: Option<String>,
    pub patient_id: Option<String>,
    /// Modality, or Modalities in Study.
    pub modalities: Vec<String>,
}

impl StudySeen {
    /// Fills what `self` lacks from `other` (the same study).
    pub fn merge(&mut self, other: &StudySeen) {
        if self.patient_name.is_none() {
            self.patient_name.clone_from(&other.patient_name);
        }
        if self.patient_id.is_none() {
            self.patient_id.clone_from(&other.patient_id);
        }
        for m in &other.modalities {
            if !self.modalities.contains(m) {
                self.modalities.push(m.clone());
            }
        }
    }
}

impl HttpBody {
    /// Every DICOM instance in the body (a single one or multipart parts).
    pub fn instances(&self) -> Vec<&DatasetRef> {
        match &self.content {
            BodyContent::Dicom(d) => vec![d],
            BodyContent::Multipart(parts) => parts
                .iter()
                .filter_map(|p| match &p.body.content {
                    BodyContent::Dicom(d) => Some(d),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// One line: what the body holds.
    pub fn summary(&self) -> String {
        let n = |count: usize, one: &str, many: &str| {
            format!("{count} {}", if count == 1 { one } else { many })
        };
        match &self.content {
            BodyContent::Empty => String::new(),
            BodyContent::DicomJson { datasets, .. } => n(*datasets, "dataset", "datasets"),
            BodyContent::Dicom(_) => "1 instance".to_owned(),
            BodyContent::Multipart(parts) => {
                let dicom = parts
                    .iter()
                    .filter(|p| matches!(p.body.content, BodyContent::Dicom(_)))
                    .count();
                if dicom == parts.len() {
                    n(dicom, "instance", "instances")
                } else {
                    n(parts.len(), "part", "parts")
                }
            }
            BodyContent::Text { .. } | BodyContent::Binary => {
                let media = self
                    .content_type
                    .as_deref()
                    .and_then(|c| c.split(';').next())
                    .unwrap_or("body")
                    .trim()
                    .to_owned();
                format!("{media}, {} bytes", self.len)
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub enum BodyContent {
    /// No body, or an empty one.
    #[default]
    Empty,
    /// DICOM JSON (PS3.18 F.2): QIDO-RS matches, WADO-RS metadata, a
    /// STOW-RS response.
    DicomJson {
        json: Arc<[u8]>,
        /// Datasets in the top-level array (1 for a single object).
        datasets: usize,
    },
    /// Text (DICOM XML, other JSON, an HTML error page, …).
    Text {
        bytes: Arc<[u8]>,
        /// Only the first part was kept.
        truncated: bool,
    },
    /// A DICOM Part-10 instance (`application/dicom`).
    Dicom(DatasetRef),
    /// `multipart/related`, split into its parts.
    Multipart(Vec<BodyPart>),
    /// Anything else (bulk data, rendered images); only its size is kept.
    Binary,
}

impl BodyContent {
    /// Parses DICOM JSON into datasets.
    pub fn dicom_json(&self) -> Option<Result<Vec<InMemDicomObject>, String>> {
        match self {
            BodyContent::DicomJson { json, .. } => Some(crate::http::parse_dicom_json(json)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BodyPart {
    pub headers: Vec<(String, String)>,
    pub body: HttpBody,
}

/// The DICOMweb service of a request, by method and path (PS3.18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WebService {
    /// QIDO-RS search at a level.
    Qido(QueryLevel),
    Wado(WadoKind),
    Stow,
    /// `?requestType=WADO`.
    WadoUri,
    /// Not recognised as DICOMweb.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueryLevel {
    Studies,
    Series,
    Instances,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WadoKind {
    /// Instances of a study, series or single instance.
    Instances,
    Metadata,
    Rendered,
    Thumbnail,
    Frames,
    Bulkdata,
}

impl WebService {
    pub fn name(self) -> &'static str {
        match self {
            WebService::Qido(QueryLevel::Studies) => "QIDO-RS studies",
            WebService::Qido(QueryLevel::Series) => "QIDO-RS series",
            WebService::Qido(QueryLevel::Instances) => "QIDO-RS instances",
            WebService::Wado(WadoKind::Instances) => "WADO-RS",
            WebService::Wado(WadoKind::Metadata) => "WADO-RS metadata",
            WebService::Wado(WadoKind::Rendered) => "WADO-RS rendered",
            WebService::Wado(WadoKind::Thumbnail) => "WADO-RS thumbnail",
            WebService::Wado(WadoKind::Frames) => "WADO-RS frames",
            WebService::Wado(WadoKind::Bulkdata) => "WADO-RS bulk data",
            WebService::Stow => "STOW-RS",
            WebService::WadoUri => "WADO-URI",
            WebService::Other => "HTTP",
        }
    }

    pub fn is_qido(self) -> bool {
        matches!(self, WebService::Qido(_))
    }
}

/// UIDs named in a DICOMweb request path (or WADO-URI query).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebResource {
    pub study: Option<String>,
    pub series: Option<String>,
    pub instance: Option<String>,
}

/// A STOW-RS response body (PS3.18 Table 10.5.3-1).
#[derive(Debug, Clone, Default)]
pub struct StowOutcome {
    /// Referenced SOP Sequence; `reason` is the Warning Reason.
    pub stored: Vec<StowInstance>,
    /// Failed SOP Sequence; `reason` is the Failure Reason.
    pub failed: Vec<StowInstance>,
}

#[derive(Debug, Clone, Default)]
pub struct StowInstance {
    pub sop_class: Option<String>,
    pub sop_instance: Option<String>,
    /// A DIMSE status code (C-STORE semantics).
    pub reason: Option<u16>,
}

/// What a transaction is: a DIMSE request or an HTTP request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operation {
    Dimse(DimseOp),
    Http(WebService),
}

impl Operation {
    pub fn name(self) -> String {
        match self {
            Operation::Dimse(op) => op.name(),
            Operation::Http(s) => s.name().to_owned(),
        }
    }
}
