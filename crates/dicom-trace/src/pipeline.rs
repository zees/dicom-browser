//! Packets in, decoded events out: slicing → reassembly → detection →
//! dissection. [`Pipeline`] is the synchronous core; [`TraceSession`] runs it
//! on a thread against a [`PacketSource`].

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crate::dimse::{DimseDissector, Out};
use crate::http::{self, HttpDissector};
use crate::model::{
    BodyContent, CloseReason, ConnectionId, ConnectionMeta, Direction, EventBatch, EventId,
    EventKind, PipelineStats, Protocol, TraceEvent, WebService, header,
};
use crate::reassembly::{ReassemblyConfig, StreamEvent, StreamId, TcpReassembler, slice_tcp};
use crate::source::{Next, PacketSource, RawPacket};
use crate::spill::Spill;

/// Ports on which a stream joined mid-stream is assumed to carry DIMSE.
pub const DEFAULT_DICOM_PORTS: [u16; 3] = [104, 11112, 4242];
/// Ports on which a stream joined mid-stream is assumed to carry HTTP
/// (8042: Orthanc).
pub const DEFAULT_HTTP_PORTS: [u16; 3] = [80, 8080, 8042];

#[derive(Debug, Clone)]
pub struct TraceConfig {
    /// DIMSE ports, for mid-stream joins and for telling server from client
    /// when no SYN or A-ASSOCIATE-RQ was captured. Streams that start with an
    /// A-ASSOCIATE-RQ are decoded on any port.
    pub dicom_ports: Vec<u16>,
    /// HTTP ports, likewise. Streams that start with an HTTP request or
    /// status line are decoded on any port.
    pub http_ports: Vec<u16>,
    /// Where C-STORE and DICOMweb instances are written; `None` keeps them
    /// in memory.
    pub spill_dir: Option<PathBuf>,
    pub reassembly: ReassemblyConfig,
}

impl Default for TraceConfig {
    fn default() -> Self {
        Self {
            dicom_ports: DEFAULT_DICOM_PORTS.to_vec(),
            http_ports: DEFAULT_HTTP_PORTS.to_vec(),
            spill_dir: None,
            reassembly: ReassemblyConfig::default(),
        }
    }
}

/// A TLS record header: handshake content type, version 3.x.
fn looks_like_tls(b: &[u8]) -> Option<bool> {
    Some(*b.first()? == 0x16 && *b.get(1)? == 0x03 && *b.get(2)? <= 0x04)
}

/// An A-ASSOCIATE-RQ header: type 01H, reserved 00H, protocol version bit 0
/// at offset 6 (D10).
fn looks_like_associate_rq(b: &[u8]) -> Option<bool> {
    if *b.first()? != 0x01 || *b.get(1)? != 0x00 {
        return Some(false);
    }
    let version = u16::from_be_bytes([*b.get(6)?, *b.get(7)?]);
    Some(version & 1 == 1)
}

/// Bytes held per stream until detection decides.
const DETECT_MAX_HOLD: usize = 64;

enum Kind {
    /// Not enough bytes yet; holds what arrived.
    Pending(Vec<(SocketAddr, SystemTime, Vec<u8>)>),
    Decoded {
        conn: ConnectionId,
        dissector: Dissector,
    },
    Tls,
    Ignored,
}

enum Dissector {
    Dimse(Box<DimseDissector>),
    Http(Box<HttpDissector>),
}

impl Dissector {
    fn on_data(
        &mut self,
        dir: Direction,
        ts: SystemTime,
        data: &[u8],
        spill: &mut Option<Spill>,
        out: &mut Out,
    ) {
        match self {
            Dissector::Dimse(d) => d.on_data(dir, ts, data, spill, out),
            Dissector::Http(d) => d.on_data(dir, ts, data, spill, out),
        }
    }

    fn on_gap(
        &mut self,
        dir: Direction,
        ts: SystemTime,
        bytes_missing: u64,
        spill: &mut Option<Spill>,
        out: &mut Out,
    ) {
        match self {
            Dissector::Dimse(d) => d.on_gap(dir, ts, bytes_missing, out),
            Dissector::Http(d) => d.on_gap(dir, ts, bytes_missing, spill, out),
        }
    }

    fn on_close(&mut self, ts: SystemTime, spill: &mut Option<Spill>, out: &mut Out) {
        match self {
            Dissector::Dimse(d) => d.on_close(ts, out),
            Dissector::Http(d) => d.on_close(ts, spill, out),
        }
    }
}

struct StreamState {
    endpoints: [SocketAddr; 2],
    syn_client: Option<SocketAddr>,
    joined_mid_stream: bool,
    opened_at: SystemTime,
    kind: Kind,
}

/// The synchronous pipeline. Feed packets with [`Pipeline::push`], collect
/// output with [`Pipeline::take_batch`], end with [`Pipeline::finish`].
pub struct Pipeline {
    cfg: TraceConfig,
    reassembler: TcpReassembler,
    streams: HashMap<StreamId, StreamState>,
    metas: HashMap<ConnectionId, ConnectionMeta>,
    dirty: Vec<ConnectionId>,
    next_conn: u64,
    spill: Option<Spill>,
    stats: PipelineStats,
    events: Vec<TraceEvent>,
    scratch: Vec<StreamEvent>,
}

impl Pipeline {
    pub fn new(cfg: TraceConfig) -> Self {
        let spill = cfg.spill_dir.clone().map(Spill::new);
        Self {
            reassembler: TcpReassembler::new(cfg.reassembly.clone()),
            cfg,
            streams: HashMap::new(),
            metas: HashMap::new(),
            dirty: Vec::new(),
            next_conn: 1,
            spill,
            stats: PipelineStats::default(),
            events: Vec::new(),
            scratch: Vec::new(),
        }
    }

    pub fn stats(&self) -> &PipelineStats {
        &self.stats
    }

    /// Bytes written to the spill directory so far.
    pub fn spilled_bytes(&self) -> u64 {
        self.spill.as_ref().map_or(0, |s| s.bytes)
    }

    /// Source-side counters (live capture: losses, raw recording); reported
    /// in the stats.
    pub fn set_source_counters(&mut self, source: &dyn PacketSource) {
        self.stats.dropped_packets = source.dropped();
        self.stats.recorded_bytes = source.recorded_bytes();
    }

    pub fn push(&mut self, packet: &RawPacket) {
        self.stats.packets += 1;
        self.stats.bytes += u64::from(packet.orig_len);
        let Some(tcp) = slice_tcp(packet) else {
            self.stats.non_tcp_packets += 1;
            return;
        };
        let mut scratch = std::mem::take(&mut self.scratch);
        self.reassembler.push(packet.ts, &tcp, &mut scratch);
        for ev in scratch.drain(..) {
            self.on_stream_event(ev);
        }
        self.scratch = scratch;
    }

    /// Flushes and closes every open stream.
    pub fn finish(&mut self) {
        let mut out = Vec::new();
        self.reassembler.finish(&mut out);
        for ev in out {
            self.on_stream_event(ev);
        }
    }

    /// Everything decoded since the previous call.
    pub fn take_batch(&mut self) -> EventBatch {
        let mut dirty = std::mem::take(&mut self.dirty);
        dirty.sort();
        dirty.dedup();
        EventBatch {
            connections: dirty
                .iter()
                .filter_map(|id| self.metas.get(id).cloned())
                .collect(),
            events: std::mem::take(&mut self.events),
            stats: self.stats.clone(),
            finished: false,
            error: None,
        }
    }

    pub fn has_output(&self) -> bool {
        !self.events.is_empty() || !self.dirty.is_empty()
    }

    fn on_stream_event(&mut self, ev: StreamEvent) {
        match ev {
            StreamEvent::Opened {
                stream,
                ts,
                endpoints,
                client,
                joined_mid_stream,
            } => {
                self.stats.tcp_streams += 1;
                self.streams.insert(
                    stream,
                    StreamState {
                        endpoints,
                        syn_client: client,
                        joined_mid_stream,
                        opened_at: ts,
                        kind: Kind::Pending(Vec::new()),
                    },
                );
            }
            StreamEvent::Data {
                stream,
                ts,
                from,
                data,
            } => self.on_data(stream, ts, from, data),
            StreamEvent::Gap {
                stream,
                ts,
                from,
                bytes_missing,
            } => {
                self.stats.gaps += 1;
                self.stats.bytes_missing += bytes_missing;
                let Some(st) = self.streams.get_mut(&stream) else {
                    return;
                };
                if let Kind::Decoded { conn, dissector } = &mut st.kind {
                    let conn = *conn;
                    let meta = self
                        .metas
                        .get_mut(&conn)
                        .expect("meta exists for every decoded stream");
                    meta.gaps += 1;
                    meta.bytes_missing += bytes_missing;
                    let dir = direction(meta, from);
                    let mut out = Out::new();
                    dissector.on_gap(dir, ts, bytes_missing, &mut self.spill, &mut out);
                    self.dirty.push(conn);
                    self.emit(conn, out);
                }
            }
            StreamEvent::Closed { stream, ts, reason } => {
                let Some(st) = self.streams.remove(&stream) else {
                    return;
                };
                match st.kind {
                    Kind::Decoded {
                        conn,
                        mut dissector,
                    } => {
                        let mut out = Out::new();
                        dissector.on_close(ts, &mut self.spill, &mut out);
                        self.emit(conn, out);
                        if let Some(meta) = self.metas.get_mut(&conn) {
                            meta.closed = Some((ts, reason));
                        }
                        self.dirty.push(conn);
                    }
                    // Ended before enough bytes arrived to classify it.
                    Kind::Pending(held) if !held.is_empty() => self.stats.ignored_streams += 1,
                    _ => {}
                }
            }
        }
    }

    fn on_data(&mut self, stream: StreamId, ts: SystemTime, from: SocketAddr, data: Vec<u8>) {
        let Some(st) = self.streams.get_mut(&stream) else {
            return;
        };
        if let Kind::Pending(held) = &mut st.kind {
            held.push((from, ts, data));
            let Some(decision) = self.detect(stream) else {
                return;
            };
            self.start(stream, decision);
            return;
        }
        self.feed(stream, ts, from, &data);
    }

    /// Classifies a pending stream from its held bytes (plan-65 §4.4):
    /// TLS, an A-ASSOCIATE-RQ, an HTTP start line, then by port.
    fn detect(&self, stream: StreamId) -> Option<Decision> {
        let st = &self.streams[&stream];
        let Kind::Pending(held) = &st.kind else {
            return None;
        };
        let total: usize = held.iter().map(|(_, _, d)| d.len()).sum();
        let mut undecided = false;
        let mut hold = DETECT_MAX_HOLD;
        for side in st.endpoints {
            let prefix: Vec<u8> = held
                .iter()
                .filter(|(f, _, _)| *f == side)
                .flat_map(|(_, _, d)| d.iter().copied())
                .take(http::LINE_MAX)
                .collect();
            if prefix.is_empty() {
                continue;
            }
            match looks_like_tls(&prefix) {
                Some(true) => return Some(Decision::Tls),
                None => undecided = true,
                Some(false) => {}
            }
            match looks_like_associate_rq(&prefix) {
                Some(true) => {
                    return Some(Decision::Dimse {
                        rq_sender: Some(side),
                    });
                }
                None => undecided = true,
                Some(false) => {}
            }
            match http::request_line(&prefix) {
                Some(true) => return Some(Decision::Http { client: Some(side) }),
                // A request line may be long (a QIDO query string).
                None => {
                    undecided = true;
                    hold = http::LINE_MAX;
                }
                Some(false) => {}
            }
            match http::status_line(&prefix) {
                Some(true) => {
                    let [a, b] = st.endpoints;
                    let client = if side == a { b } else { a };
                    return Some(Decision::Http {
                        client: Some(client),
                    });
                }
                None => undecided = true,
                Some(false) => {}
            }
        }
        if undecided && total < hold {
            return None;
        }
        let on = |ports: &[u16]| st.endpoints.iter().any(|e| ports.contains(&e.port()));
        Some(if on(&self.cfg.dicom_ports) {
            Decision::Dimse { rq_sender: None }
        } else if on(&self.cfg.http_ports) {
            Decision::Http { client: None }
        } else {
            Decision::Ignored
        })
    }

    fn start(&mut self, stream: StreamId, decision: Decision) {
        let st = self.streams.get_mut(&stream).expect("stream is pending");
        let Kind::Pending(held) = std::mem::replace(&mut st.kind, Kind::Ignored) else {
            return;
        };
        let (protocol, sender, dissector) = match decision {
            Decision::Tls => {
                self.stats.tls_streams += 1;
                st.kind = Kind::Tls;
                return;
            }
            Decision::Ignored => {
                self.stats.ignored_streams += 1;
                return;
            }
            Decision::Dimse { rq_sender } => {
                self.stats.dimse_streams += 1;
                (
                    Protocol::Dimse,
                    rq_sender,
                    Dissector::Dimse(Box::new(DimseDissector::new(rq_sender.is_some()))),
                )
            }
            Decision::Http { client } => {
                self.stats.http_streams += 1;
                (
                    Protocol::Http,
                    client,
                    Dissector::Http(Box::new(HttpDissector::new())),
                )
            }
        };
        let conn = ConnectionId(self.next_conn);
        self.next_conn += 1;
        let [a, b] = st.endpoints;
        let ports = match protocol {
            Protocol::Dimse => &self.cfg.dicom_ports,
            Protocol::Http => &self.cfg.http_ports,
        };
        let (client, roles_guessed) = match (st.syn_client, sender) {
            (Some(c), _) | (None, Some(c)) => (c, false),
            (None, None) => match (ports.contains(&a.port()), ports.contains(&b.port())) {
                (true, false) => (b, false),
                (false, true) => (a, false),
                _ => (a, true),
            },
        };
        let server = if client == a { b } else { a };
        self.metas.insert(
            conn,
            ConnectionMeta {
                id: conn,
                protocol,
                client,
                server,
                roles_guessed,
                joined_mid_stream: st.joined_mid_stream,
                opened_at: st.opened_at,
                closed: None,
                gaps: 0,
                bytes_missing: 0,
                bytes: [0; 2],
            },
        );
        self.dirty.push(conn);
        st.kind = Kind::Decoded { conn, dissector };
        for (from, ts, data) in held {
            self.feed(stream, ts, from, &data);
        }
    }

    fn feed(&mut self, stream: StreamId, ts: SystemTime, from: SocketAddr, data: &[u8]) {
        let Some(st) = self.streams.get_mut(&stream) else {
            return;
        };
        let Kind::Decoded { conn, dissector } = &mut st.kind else {
            return;
        };
        let conn = *conn;
        let meta = self
            .metas
            .get_mut(&conn)
            .expect("meta exists for every decoded stream");
        let dir = direction(meta, from);
        meta.bytes[dir.index()] += data.len() as u64;
        let mut out = Out::new();
        dissector.on_data(dir, ts, data, &mut self.spill, &mut out);
        self.emit(conn, out);
    }

    fn emit(&mut self, conn: ConnectionId, out: Out) {
        self.events
            .extend(out.into_iter().map(|(ts, direction, kind)| TraceEvent {
                id: EventId::UNASSIGNED,
                ts,
                connection: conn,
                direction,
                kind,
            }));
    }
}

enum Decision {
    Tls,
    Ignored,
    Dimse { rq_sender: Option<SocketAddr> },
    Http { client: Option<SocketAddr> },
}

fn direction(meta: &ConnectionMeta, from: SocketAddr) -> Direction {
    if from == meta.client {
        Direction::ClientToServer
    } else {
        Direction::ServerToClient
    }
}

/// Decodes a whole source synchronously (capture files, tests).
pub fn decode_all(
    source: &mut dyn PacketSource,
    cfg: TraceConfig,
) -> Result<EventBatch, crate::SourceError> {
    let mut p = Pipeline::new(cfg);
    loop {
        match source.next()? {
            Next::Packet(packet) => p.push(&packet),
            Next::Idle => {}
            Next::End => break,
        }
    }
    p.set_source_counters(source);
    p.finish();
    let mut batch = p.take_batch();
    batch.finished = true;
    Ok(batch)
}

/// How often the session thread sends what it has decoded.
const BATCH_INTERVAL: Duration = Duration::from_millis(100);
/// Events after which a batch goes out early.
const BATCH_MAX_EVENTS: usize = 5_000;

/// Handle to a running [`TraceSession`]. Dropping it stops the session.
pub struct TraceHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TraceHandle {
    /// Asks the pipeline to stop without waiting: it flushes and sends a
    /// final batch, which the receiver should keep draining for.
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Stops the pipeline and joins the thread. A final batch is sent if the
    /// channel has room for it.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            log::error!("trace: pipeline thread panicked");
        }
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for TraceHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct TraceSession;

impl TraceSession {
    /// Runs `source` through a pipeline on a thread. Batches arrive at most
    /// every 100 ms; the last one has `finished` set. Delivery is lossless:
    /// when the receiver lags, the pipeline waits.
    pub fn start(
        mut source: Box<dyn PacketSource>,
        cfg: TraceConfig,
    ) -> std::io::Result<(TraceHandle, Receiver<EventBatch>)> {
        let (tx, rx) = mpsc::sync_channel::<EventBatch>(16);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let thread = std::thread::Builder::new()
            .name("dicom-trace-pipeline".into())
            .spawn(move || {
                let mut p = Pipeline::new(cfg);
                let mut last_send = Instant::now();
                let mut error = None;
                loop {
                    if stop_thread.load(Ordering::Relaxed) {
                        break;
                    }
                    match source.next() {
                        Ok(Next::Packet(packet)) => p.push(&packet),
                        Ok(Next::Idle) => {}
                        Ok(Next::End) => break,
                        Err(e) => {
                            error = Some(e.to_string());
                            break;
                        }
                    }
                    p.set_source_counters(source.as_ref());
                    let due =
                        last_send.elapsed() >= BATCH_INTERVAL || p.events.len() >= BATCH_MAX_EVENTS;
                    if due && p.has_output() {
                        if !send(&tx, p.take_batch(), &stop_thread) {
                            return;
                        }
                        last_send = Instant::now();
                    }
                }
                p.finish();
                let mut batch = p.take_batch();
                batch.finished = true;
                batch.error = error;
                // A stopped session still reports what it decoded, unless the
                // channel is full: `stop()` may be called by the thread that
                // drains it, so waiting here could deadlock the join.
                send(&tx, batch, &stop_thread);
            })?;
        Ok((
            TraceHandle {
                stop,
                thread: Some(thread),
            },
            rx,
        ))
    }
}

/// Blocking send that still honours the stop flag. `false` = stop.
fn send(tx: &SyncSender<EventBatch>, mut batch: EventBatch, stop: &AtomicBool) -> bool {
    loop {
        match tx.try_send(batch) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(b)) => {
                if stop.load(Ordering::Relaxed) {
                    return false;
                }
                batch = b;
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

impl CloseReason {
    pub fn describe(self) -> &'static str {
        match self {
            CloseReason::Fin => "closed (FIN)",
            CloseReason::Rst => "reset (RST)",
            CloseReason::Idle => "idle timeout",
            CloseReason::Reused => "superseded by a new connection on the same ports",
            CloseReason::EndOfCapture => "still open at end of capture",
        }
    }
}

impl EventKind {
    /// Short label for tables.
    pub fn label(&self) -> String {
        match self {
            EventKind::AssociateRq(_) => "A-ASSOCIATE-RQ".into(),
            EventKind::AssociateAc(_) => "A-ASSOCIATE-AC".into(),
            EventKind::AssociateRj { .. } => "A-ASSOCIATE-RJ".into(),
            EventKind::ReleaseRq => "A-RELEASE-RQ".into(),
            EventKind::ReleaseRp => "A-RELEASE-RP".into(),
            EventKind::Abort { .. } => "A-ABORT".into(),
            EventKind::Dimse(m) => m.op.name(),
            EventKind::Desync { .. } => "capture gap".into(),
            EventKind::ProtocolError { .. } => "protocol error".into(),
            EventKind::HttpRequest(r) => match r.service {
                WebService::Other => r.method.clone(),
                s => format!("{} {}", r.method, s.name()),
            },
            EventKind::HttpResponse(r) => format!("{} response", r.service.name()),
        }
    }

    /// The decoded status of a DIMSE message or HTTP response, with the
    /// code as shown (`0000` for DIMSE, `200` for HTTP).
    pub fn status(&self) -> Option<(String, crate::describe::StatusInfo)> {
        match self {
            EventKind::Dimse(m) => {
                let code = m.status?;
                Some((
                    format!("{code:04X}"),
                    crate::describe::describe_status(m.op, code),
                ))
            }
            EventKind::HttpResponse(r) => Some((
                r.status.to_string(),
                crate::describe::describe_http_response(r),
            )),
            _ => None,
        }
    }

    /// The message's number, and whether it is the number of the request
    /// it answers (DIMSE Message ID / Being Responded To, HTTP position).
    pub fn message_number(&self) -> Option<(u32, bool)> {
        match self {
            // A response is identified by the request it answers, even
            // when it also carries a Message ID of its own.
            EventKind::Dimse(m) => match (m.op.is_response(), m.message_id, m.responds_to) {
                (true, _, Some(id)) | (false, None, Some(id)) => Some((u32::from(id), true)),
                (_, Some(id), _) => Some((u32::from(id), false)),
                _ => None,
            },
            EventKind::HttpRequest(r) => Some((r.seq, false)),
            EventKind::HttpResponse(r) => Some((r.seq?, true)),
            _ => None,
        }
    }

    /// One line of what the event carries, for the table's "instance /
    /// details" column and the exports.
    pub fn details(&self) -> String {
        use crate::describe::{describe_abort, describe_reject};
        match self {
            EventKind::AssociateRq(rq) => format!(
                "{} → {}, {} presentation contexts",
                rq.calling_ae,
                rq.called_ae,
                rq.contexts.len()
            ),
            EventKind::AssociateAc(ac) => {
                let accepted = ac.contexts.iter().filter(|c| c.accepted()).count();
                format!("{accepted} of {} contexts accepted", ac.contexts.len())
            }
            EventKind::AssociateRj {
                result,
                source,
                reason,
            } => describe_reject(*result, *source, *reason),
            EventKind::Abort { source, reason } => describe_abort(*source, *reason),
            EventKind::ReleaseRq | EventKind::ReleaseRp => String::new(),
            EventKind::Desync { bytes_missing, .. } => {
                format!("{bytes_missing} bytes missing from the capture")
            }
            EventKind::ProtocolError { message } => message.clone(),
            EventKind::Dimse(m) => {
                let mut parts = Vec::new();
                if let Some(uid) = m.command.sop_instance() {
                    parts.push(uid.to_owned());
                }
                if let Some(dest) = &m.command.move_destination {
                    parts.push(format!("to {dest}"));
                }
                if let (Some(c), Some(f)) = (m.command.completed, m.command.failed) {
                    let r = m
                        .command
                        .remaining
                        .map(|r| format!(", {r} remaining"))
                        .unwrap_or_default();
                    parts.push(format!("{c} completed, {f} failed{r}"));
                }
                if let Some(comment) = &m.command.error_comment {
                    parts.push(format!("\"{comment}\""));
                }
                if let Some(ds) = &m.dataset {
                    let values: Vec<&str> =
                        ds.summary.iter().map(|(_, v)| v.as_str()).take(3).collect();
                    if parts.is_empty() && !values.is_empty() {
                        parts.push(values.join(" · "));
                    }
                }
                if m.parse_error.is_some() {
                    parts.push("⚠ decoding problem".to_owned());
                }
                parts.join("  ")
            }
            EventKind::HttpRequest(r) => {
                let mut parts = vec![r.target.clone()];
                let body = r.body.summary();
                if !body.is_empty() {
                    parts.push(body);
                }
                if r.body.problem.is_some() {
                    parts.push("⚠ incomplete or not decodable".to_owned());
                }
                parts.join("  ")
            }
            EventKind::HttpResponse(r) => {
                let mut parts = Vec::new();
                match (&r.body.content, r.service) {
                    (BodyContent::DicomJson { datasets, .. }, WebService::Qido(_)) => {
                        parts.push(format!(
                            "{datasets} {}",
                            if *datasets == 1 { "match" } else { "matches" }
                        ));
                    }
                    _ => {
                        let body = r.body.summary();
                        if !body.is_empty() {
                            parts.push(body);
                        }
                    }
                }
                if let Some(s) = &r.stow {
                    parts.push(format!(
                        "{} stored, {} failed",
                        s.stored.len(),
                        s.failed.len()
                    ));
                }
                if let Some(w) = header(&r.headers, "warning") {
                    parts.push(format!("Warning: {w}"));
                }
                if r.body.problem.is_some() {
                    parts.push("⚠ incomplete or not decodable".to_owned());
                }
                parts.join("  ")
            }
        }
    }
}
