//! [`TraceStore`]: the decoded trace as the UI sees it — connections with
//! their association (or HTTP session) state, numbered events, and
//! request/response transactions. Ported from `dicom-trace`'s `EventStore`;
//! the store now creates associations itself (D8) and pairs responses with
//! requests: DIMSE by message ID, HTTP by position on the connection.

use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, SystemTime};

use crate::describe::{StatusCategory, describe_http_response, describe_status};
use crate::model::{
    AssociateAc, AssociateRq, ConnectionId, ConnectionMeta, DatasetStorage, DimseMessage, DimseOp,
    Direction, EventBatch, EventId, EventKind, HttpBody, HttpRequest, HttpResponse,
    NegotiatedContext, Operation, PipelineStats, Protocol, StudySeen, TraceEvent, header,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TxId(pub usize);

#[derive(Debug, Clone)]
pub struct Budget {
    pub max_events: usize,
    pub max_spill_bytes: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_events: 200_000,
            max_spill_bytes: 1 << 30,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssociationState {
    /// Joined mid-stream: no A-ASSOCIATE was captured.
    Unknown,
    Requested,
    Accepted,
    Rejected,
    Released,
    Aborted,
}

#[derive(Debug, Clone)]
pub struct Association {
    pub calling_ae: Option<String>,
    pub called_ae: Option<String>,
    pub state: AssociationState,
    pub rq: Option<EventId>,
    pub ac: Option<EventId>,
    /// From the A-ASSOCIATE-AC, joined with the RQ.
    pub contexts: Vec<NegotiatedContext>,
    /// A capture gap hit this association.
    pub desynced: bool,
    /// The C-MOVE whose sub-operations this association carries.
    pub move_parent: Option<MoveLink>,
}

/// Link from a C-MOVE store sub-association to its C-MOVE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveLink {
    pub tx: TxId,
    /// Confirmed by Move Originator AE / Message ID (0000,1030/1031) on a
    /// C-STORE-RQ; otherwise inferred from the called AE (= Move
    /// Destination) of an association opened while the C-MOVE was pending.
    pub confirmed: bool,
}

/// An HTTP connection: who talked, as far as the headers say.
#[derive(Debug, Clone, Default)]
pub struct HttpSession {
    /// `Host` of the first request.
    pub host: Option<String>,
    /// `User-Agent` of the first request.
    pub user_agent: Option<String>,
    /// `Server` of the first response.
    pub server_software: Option<String>,
    /// A capture gap hit this connection.
    pub desynced: bool,
}

/// Protocol-specific part of a connection.
#[derive(Debug, Clone)]
pub enum ConnectionBody {
    Dimse(Association),
    Http(HttpSession),
}

#[derive(Debug, Clone, Default)]
pub struct ConnectionStats {
    pub requests: usize,
    pub failed: usize,
    pub warnings: usize,
}

#[derive(Debug, Clone)]
pub struct Connection {
    pub meta: ConnectionMeta,
    pub body: ConnectionBody,
    pub event_ids: Vec<EventId>,
    pub stats: ConnectionStats,
}

impl Connection {
    /// The DICOM association; `None` for an HTTP connection.
    pub fn association(&self) -> Option<&Association> {
        match &self.body {
            ConnectionBody::Dimse(a) => Some(a),
            ConnectionBody::Http(_) => None,
        }
    }

    fn association_mut(&mut self) -> Option<&mut Association> {
        match &mut self.body {
            ConnectionBody::Dimse(a) => Some(a),
            ConnectionBody::Http(_) => None,
        }
    }

    /// The HTTP session; `None` for a DICOM association.
    pub fn http(&self) -> Option<&HttpSession> {
        match &self.body {
            ConnectionBody::Http(h) => Some(h),
            ConnectionBody::Dimse(_) => None,
        }
    }

    /// `#3 CALLING → CALLED`, or `#4 HTTP host` — for lists and links.
    pub fn label(&self) -> String {
        let id = self.meta.id.0;
        match &self.body {
            ConnectionBody::Dimse(a) => format!(
                "#{id} {} → {}",
                a.calling_ae.as_deref().unwrap_or("?"),
                a.called_ae.as_deref().unwrap_or("?")
            ),
            ConnectionBody::Http(h) => match &h.host {
                Some(host) => format!("#{id} HTTP {host}"),
                None => format!("#{id} HTTP {}", self.meta.server),
            },
        }
    }

    /// A capture gap hit the connection.
    pub fn desynced(&self) -> bool {
        match &self.body {
            ConnectionBody::Dimse(a) => a.desynced,
            ConnectionBody::Http(h) => h.desynced,
        }
    }
}

/// A request and everything that answered it.
#[derive(Debug, Clone)]
pub struct Transaction {
    pub id: TxId,
    pub connection: ConnectionId,
    pub request: EventId,
    pub op: Operation,
    /// DIMSE: the Message ID; HTTP: the request's position on the
    /// connection.
    pub message_id: u32,
    /// Pending (or 1xx interim) responses and the final one, in order.
    pub responses: Vec<EventId>,
    pub cancel: Option<EventId>,
    /// DIMSE status or HTTP status code.
    pub final_status: Option<u16>,
    pub final_category: Option<StatusCategory>,
    /// Request → final response (HTTP: first byte to first byte).
    pub rtt: Option<Duration>,
    /// C-MOVE: the Move Destination AE.
    pub move_destination: Option<String>,
    /// C-MOVE: the store sub-associations it triggered, in capture order.
    pub sub_associations: Vec<ConnectionId>,
}

/// The presentation contexts of an association, with the A-ASSOCIATE-RQ/AC
/// they come from.
pub struct Negotiation<'a> {
    pub rq: Option<&'a AssociateRq>,
    pub ac: Option<&'a AssociateAc>,
    /// The AC's contexts joined with the RQ, plus proposed contexts the AC
    /// left out; only the proposed ones without an AC. `result` is
    /// `u8::MAX` where no answer was captured.
    pub rows: Vec<NegotiatedContext>,
}

/// The HTTP traffic of one study, across every connection that carried it:
/// a DICOMweb client opens connections in parallel and reuses them for
/// other studies, so for HTTP the study, not the connection, is what the
/// user looks for.
#[derive(Debug, Clone)]
pub struct WebStudy {
    /// From the request path, or the request body (STOW-RS); `None`
    /// collects requests naming no study
    /// (searches, other HTTP) and responses whose request is not captured.
    pub study_uid: Option<String>,
    /// Requests, their responses, and capture gaps / protocol errors of the
    /// connections while they carried this study; in event order.
    pub events: Vec<EventId>,
    /// In order of first use.
    pub connections: Vec<ConnectionId>,
    pub requests: usize,
    pub failed: usize,
    pub warnings: usize,
    /// A capture gap hit one of its exchanges.
    pub desynced: bool,
    pub first_seen: SystemTime,
}

#[derive(Debug, Clone, Default)]
pub struct StoreStats {
    pub failures: usize,
    pub warnings: usize,
    /// Final response statuses.
    pub status_histogram: BTreeMap<u16, usize>,
    /// Responses without a captured request (joined mid-stream).
    pub unmatched_responses: usize,
    /// Events refused because the budget was exhausted.
    pub events_over_budget: u64,
    pub spilled_bytes: u64,
}

#[derive(Default)]
pub struct TraceStore {
    connections: Vec<Connection>,
    conn_index: HashMap<ConnectionId, usize>,
    events: Vec<TraceEvent>,
    /// Parallel to `events`.
    event_tx: Vec<Option<TxId>>,
    transactions: Vec<Transaction>,
    /// Open requests by (connection, request direction, message ID).
    open_tx: HashMap<(ConnectionId, Direction, u16), TxId>,
    /// Open HTTP requests by (connection, position).
    http_open: HashMap<(ConnectionId, u32), TxId>,
    /// HTTP responses decoded before their request completed (a server
    /// answering an upload early), by (connection, position).
    http_early: HashMap<(ConnectionId, u32), Vec<EventId>>,
    web_studies: Vec<WebStudy>,
    web_study_index: HashMap<Option<String>, usize>,
    /// Parallel to `events`.
    event_web_study: Vec<Option<usize>>,
    /// The study of each HTTP connection's latest request.
    conn_web_study: HashMap<ConnectionId, usize>,
    /// What the bodies tell about each study (patient, modalities).
    study_info: HashMap<String, StudySeen>,
    pipeline: PipelineStats,
    stats: StoreStats,
    budget: Budget,
    budget_exceeded: bool,
    finished: bool,
    error: Option<String>,
}

impl TraceStore {
    pub fn new(budget: Budget) -> Self {
        Self {
            budget,
            ..Default::default()
        }
    }

    /// Applies a batch. Returns `false` once the budget is exhausted; the
    /// caller should then stop a live capture. Events beyond the budget are
    /// counted, never silently dropped.
    pub fn ingest(&mut self, batch: EventBatch) -> bool {
        for meta in batch.connections {
            match self.conn_index.get(&meta.id) {
                Some(&i) => self.connections[i].meta = meta,
                None => self.add_connection(meta),
            }
        }
        self.pipeline = batch.stats;
        self.finished |= batch.finished;
        if batch.error.is_some() {
            self.error = batch.error;
        }
        for mut ev in batch.events {
            if !self.budget_exceeded
                && (self.events.len() >= self.budget.max_events
                    || self.stats.spilled_bytes + self.pipeline.recorded_bytes
                        >= self.budget.max_spill_bytes)
            {
                self.budget_exceeded = true;
                log::warn!("trace: budget exhausted after {} events", self.events.len());
            }
            if self.budget_exceeded {
                self.stats.events_over_budget += 1;
                continue;
            }
            ev.id = EventId(self.events.len() as u64);
            self.apply(&ev);
            self.events.push(ev);
        }
        !self.budget_exceeded
    }

    fn add_connection(&mut self, meta: ConnectionMeta) {
        let state = if meta.joined_mid_stream {
            AssociationState::Unknown
        } else {
            AssociationState::Requested
        };
        let body = match meta.protocol {
            Protocol::Dimse => ConnectionBody::Dimse(Association {
                calling_ae: None,
                called_ae: None,
                state,
                rq: None,
                ac: None,
                contexts: Vec::new(),
                desynced: false,
                move_parent: None,
            }),
            Protocol::Http => ConnectionBody::Http(HttpSession::default()),
        };
        self.conn_index.insert(meta.id, self.connections.len());
        self.connections.push(Connection {
            meta,
            body,
            event_ids: Vec::new(),
            stats: ConnectionStats::default(),
        });
    }

    fn conn_mut(&mut self, ev: &TraceEvent) -> &mut Connection {
        if !self.conn_index.contains_key(&ev.connection) {
            // The pipeline always announces a connection before its events;
            // tolerate a caller that doesn't.
            let unspecified = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0);
            let protocol = match ev.kind {
                EventKind::HttpRequest(_) | EventKind::HttpResponse(_) => Protocol::Http,
                _ => Protocol::Dimse,
            };
            self.add_connection(ConnectionMeta {
                id: ev.connection,
                protocol,
                client: unspecified,
                server: unspecified,
                roles_guessed: true,
                joined_mid_stream: true,
                opened_at: ev.ts,
                closed: None,
                gaps: 0,
                bytes_missing: 0,
                bytes: [0; 2],
            });
        }
        let i = self.conn_index[&ev.connection];
        &mut self.connections[i]
    }

    fn apply(&mut self, ev: &TraceEvent) {
        let id = ev.id;
        let conn = self.conn_mut(ev);
        conn.event_ids.push(id);
        let mut tx = None;
        match &ev.kind {
            EventKind::Desync { .. } => match &mut conn.body {
                ConnectionBody::Dimse(a) => a.desynced = true,
                ConnectionBody::Http(h) => h.desynced = true,
            },
            EventKind::ProtocolError { .. } => {}
            EventKind::HttpRequest(r) => {
                if let ConnectionBody::Http(h) = &mut conn.body {
                    let first = |v: &mut Option<String>, name: &str| {
                        if v.is_none() {
                            *v = header(&r.headers, name).map(str::to_owned);
                        }
                    };
                    first(&mut h.host, "host");
                    first(&mut h.user_agent, "user-agent");
                }
                self.count_spilled(&r.body);
                tx = self.pair_http_request(ev, r);
            }
            EventKind::HttpResponse(r) => {
                if let ConnectionBody::Http(h) = &mut conn.body
                    && h.server_software.is_none()
                {
                    h.server_software = header(&r.headers, "server").map(str::to_owned);
                }
                self.count_spilled(&r.body);
                tx = self.pair_http_response(ev, r);
            }
            EventKind::Dimse(m) => {
                if let Some(ds) = &m.dataset
                    && matches!(ds.storage, DatasetStorage::Spilled(_))
                {
                    self.stats.spilled_bytes += ds.len;
                }
                if m.op == DimseOp::CStoreRq
                    && let Some(mid) = m.command.move_originator_message_id
                {
                    self.confirm_move_parent(ev, mid, m.command.move_originator_ae.as_deref());
                }
                tx = self.pair(ev, m);
            }
            kind => {
                if let Some(assoc) = conn.association_mut() {
                    match kind {
                        EventKind::AssociateRq(rq) => {
                            assoc.calling_ae = Some(rq.calling_ae.clone());
                            assoc.called_ae = Some(rq.called_ae.clone());
                            assoc.state = AssociationState::Requested;
                            assoc.rq = Some(id);
                            self.infer_move_parent(ev, &rq.calling_ae, &rq.called_ae);
                        }
                        EventKind::AssociateAc(ac) => {
                            assoc
                                .calling_ae
                                .get_or_insert_with(|| ac.calling_ae.clone());
                            assoc.called_ae.get_or_insert_with(|| ac.called_ae.clone());
                            assoc.state = AssociationState::Accepted;
                            assoc.ac = Some(id);
                            assoc.contexts = ac.contexts.clone();
                        }
                        EventKind::AssociateRj { .. } => assoc.state = AssociationState::Rejected,
                        EventKind::ReleaseRq | EventKind::ReleaseRp => {
                            if assoc.state != AssociationState::Aborted {
                                assoc.state = AssociationState::Released;
                            }
                        }
                        EventKind::Abort { .. } => assoc.state = AssociationState::Aborted,
                        _ => {}
                    }
                }
            }
        }
        self.event_tx.push(tx);
        let study = self.index_web_study(ev, tx);
        self.event_web_study.push(study);
    }

    /// Files an HTTP event under its study (plan-65 §16): a request by the
    /// study in its path, a response with its request, a gap or protocol
    /// error with the connection's latest request.
    fn index_web_study(&mut self, ev: &TraceEvent, tx: Option<TxId>) -> Option<usize> {
        let bodies = match &ev.kind {
            EventKind::HttpRequest(r) => vec![&r.body],
            EventKind::HttpResponse(r) => vec![&r.body],
            _ => Vec::new(),
        };
        for seen in bodies.iter().flat_map(|b| &b.studies) {
            self.study_info
                .entry(seen.study_uid.clone())
                .and_modify(|s| s.merge(seen))
                .or_insert_with(|| seen.clone());
        }
        let g = match &ev.kind {
            EventKind::HttpRequest(r) => {
                // The path's study, else the one study the body names (a
                // STOW-RS to `…/studies`).
                let uid = r
                    .resource
                    .study
                    .clone()
                    .or_else(|| match r.body.studies.as_slice() {
                        [one] => Some(one.study_uid.clone()),
                        _ => None,
                    });
                let g = self.web_study(uid, ev.ts);
                self.web_studies[g].requests += 1;
                self.conn_web_study.insert(ev.connection, g);
                // Responses that arrived before the request completed.
                let early: Vec<EventId> = tx
                    .map(|t| self.transactions[t.0].responses.clone())
                    .unwrap_or_default();
                for id in early {
                    self.event_web_study[id.0 as usize] = Some(g);
                    if let Some(EventKind::HttpResponse(resp)) =
                        self.events.get(id.0 as usize).map(|e| &e.kind)
                    {
                        let resp = resp.clone();
                        self.file_response(g, id, ev.connection, &resp);
                    }
                }
                g
            }
            EventKind::HttpResponse(r) => {
                let g = match tx {
                    Some(t) => {
                        let request = self.transactions[t.0].request;
                        self.event_web_study[request.0 as usize]?
                    }
                    // Its request is still being received: filed then.
                    None if r
                        .seq
                        .is_some_and(|s| self.http_early.contains_key(&(ev.connection, s))) =>
                    {
                        return None;
                    }
                    // No request captured: the study the body names, if one.
                    None => {
                        let uid = match r.body.studies.as_slice() {
                            [one] => Some(one.study_uid.clone()),
                            _ => None,
                        };
                        self.web_study(uid, ev.ts)
                    }
                };
                self.file_response(g, ev.id, ev.connection, r);
                return Some(g);
            }
            EventKind::Desync { .. } | EventKind::ProtocolError { .. }
                if self
                    .connection(ev.connection)
                    .is_some_and(|c| c.meta.protocol == Protocol::Http) =>
            {
                let g = match self.conn_web_study.get(&ev.connection) {
                    Some(&g) => g,
                    None => self.web_study(None, ev.ts),
                };
                if matches!(ev.kind, EventKind::Desync { .. }) {
                    self.web_studies[g].desynced = true;
                }
                g
            }
            _ => return None,
        };
        let s = &mut self.web_studies[g];
        s.events.push(ev.id);
        if !s.connections.contains(&ev.connection) {
            s.connections.push(ev.connection);
        }
        Some(g)
    }

    fn web_study(&mut self, uid: Option<String>, ts: SystemTime) -> usize {
        if let Some(&g) = self.web_study_index.get(&uid) {
            return g;
        }
        let g = self.web_studies.len();
        self.web_study_index.insert(uid.clone(), g);
        self.web_studies.push(WebStudy {
            study_uid: uid,
            events: Vec::new(),
            connections: Vec::new(),
            requests: 0,
            failed: 0,
            warnings: 0,
            desynced: false,
            first_seen: ts,
        });
        g
    }

    /// Adds a response to a study, keeping event order (an early response
    /// is filed after later events).
    fn file_response(&mut self, g: usize, id: EventId, conn: ConnectionId, r: &HttpResponse) {
        let s = &mut self.web_studies[g];
        let at = s.events.partition_point(|e| *e < id);
        s.events.insert(at, id);
        if !s.connections.contains(&conn) {
            s.connections.push(conn);
        }
        if !r.is_interim() {
            match describe_http_response(r).category {
                StatusCategory::Failure => s.failed += 1,
                StatusCategory::Warning => s.warnings += 1,
                _ => {}
            }
        }
    }

    /// DICOMweb instances written to the spill directory count against the
    /// byte budget like C-STORE instances.
    fn count_spilled(&mut self, body: &HttpBody) {
        for d in body.instances() {
            if matches!(d.storage, DatasetStorage::Spilled(_)) {
                self.stats.spilled_bytes += d.len;
            }
        }
    }

    fn pair_http_request(&mut self, ev: &TraceEvent, r: &HttpRequest) -> Option<TxId> {
        let conn_i = self.conn_index[&ev.connection];
        let tx = TxId(self.transactions.len());
        self.transactions.push(Transaction {
            id: tx,
            connection: ev.connection,
            request: ev.id,
            op: Operation::Http(r.service),
            message_id: r.seq,
            responses: Vec::new(),
            cancel: None,
            final_status: None,
            final_category: None,
            rtt: None,
            move_destination: None,
            sub_associations: Vec::new(),
        });
        self.connections[conn_i].stats.requests += 1;
        let key = (ev.connection, r.seq);
        self.http_open.insert(key, tx);
        for early in self.http_early.remove(&key).unwrap_or_default() {
            self.stats.unmatched_responses -= 1;
            let Some(EventKind::HttpResponse(resp)) =
                self.events.get(early.0 as usize).map(|e| &e.kind)
            else {
                continue;
            };
            let (resp_ts, final_status) = (
                self.events[early.0 as usize].ts,
                (!resp.is_interim()).then(|| (resp.status, describe_http_response(resp).category)),
            );
            if final_status.is_some() {
                self.http_open.remove(&key);
            }
            self.attach_response(tx, early, resp_ts, ev.ts, final_status);
            self.event_tx[early.0 as usize] = Some(tx);
        }
        Some(tx)
    }

    fn pair_http_response(&mut self, ev: &TraceEvent, r: &HttpResponse) -> Option<TxId> {
        let conn_i = self.conn_index[&ev.connection];
        let final_status =
            (!r.is_interim()).then(|| (r.status, describe_http_response(r).category));
        if let Some((code, category)) = final_status {
            *self.stats.status_histogram.entry(code).or_default() += 1;
            let cstats = &mut self.connections[conn_i].stats;
            match category {
                StatusCategory::Failure => {
                    self.stats.failures += 1;
                    cstats.failed += 1;
                }
                StatusCategory::Warning => {
                    self.stats.warnings += 1;
                    cstats.warnings += 1;
                }
                _ => {}
            }
        }
        let Some(seq) = r.seq else {
            self.stats.unmatched_responses += 1;
            return None;
        };
        let key = (ev.connection, seq);
        let Some(&tx) = self.http_open.get(&key) else {
            self.http_early.entry(key).or_default().push(ev.id);
            self.stats.unmatched_responses += 1;
            return None;
        };
        let request_ts = self.events[self.transactions[tx.0].request.0 as usize].ts;
        if final_status.is_some() {
            self.http_open.remove(&key);
        }
        self.attach_response(tx, ev.id, ev.ts, request_ts, final_status);
        Some(tx)
    }

    /// Adds a response to a transaction; a final one closes it.
    fn attach_response(
        &mut self,
        tx: TxId,
        response: EventId,
        response_ts: std::time::SystemTime,
        request_ts: std::time::SystemTime,
        final_status: Option<(u16, StatusCategory)>,
    ) {
        let t = &mut self.transactions[tx.0];
        t.responses.push(response);
        if let Some((code, category)) = final_status {
            t.final_status = Some(code);
            t.final_category = Some(category);
            t.rtt = response_ts.duration_since(request_ts).ok();
        }
    }

    fn pair(&mut self, ev: &TraceEvent, m: &DimseMessage) -> Option<TxId> {
        let (op, message_id, responds_to, status) = (m.op, m.message_id, m.responds_to, m.status);
        let conn_i = self.conn_index[&ev.connection];
        if op == DimseOp::CCancelRq {
            let tx = *self
                .open_tx
                .get(&(ev.connection, ev.direction, responds_to?))?;
            self.transactions[tx.0].cancel = Some(ev.id);
            return Some(tx);
        }
        if !op.is_response() {
            let message_id = message_id?;
            let tx = TxId(self.transactions.len());
            self.transactions.push(Transaction {
                id: tx,
                connection: ev.connection,
                request: ev.id,
                op: Operation::Dimse(op),
                message_id: u32::from(message_id),
                responses: Vec::new(),
                cancel: None,
                final_status: None,
                final_category: None,
                rtt: None,
                move_destination: (op == DimseOp::CMoveRq)
                    .then(|| m.command.move_destination.clone())
                    .flatten(),
                sub_associations: Vec::new(),
            });
            self.open_tx
                .insert((ev.connection, ev.direction, message_id), tx);
            self.connections[conn_i].stats.requests += 1;
            return Some(tx);
        }

        let pending = matches!(status, Some(0xFF00 | 0xFF01));
        if let Some(code) = status.filter(|_| !pending) {
            *self.stats.status_histogram.entry(code).or_default() += 1;
            let cstats = &mut self.connections[conn_i].stats;
            match describe_status(op, code).category {
                StatusCategory::Failure => {
                    self.stats.failures += 1;
                    cstats.failed += 1;
                }
                StatusCategory::Warning => {
                    self.stats.warnings += 1;
                    cstats.warnings += 1;
                }
                _ => {}
            }
        }
        let key = (
            ev.connection,
            ev.direction.reversed(),
            responds_to.unwrap_or(u16::MAX),
        );
        let Some(&tx) = responds_to.and_then(|_| self.open_tx.get(&key)) else {
            self.stats.unmatched_responses += 1;
            return None;
        };
        let request_ts = self.events[self.transactions[tx.0].request.0 as usize].ts;
        let final_status = status
            .filter(|_| !pending)
            .map(|code| (code, describe_status(op, code).category));
        if !pending {
            self.open_tx.remove(&key);
        }
        self.attach_response(tx, ev.id, ev.ts, request_ts, final_status);
        Some(tx)
    }

    /// A new association whose called AE is the Move Destination of a
    /// C-MOVE pending on another connection is taken for its store
    /// sub-association. Among several candidates, one whose association
    /// was called on the AE that now calls (the move SCP) wins, then the
    /// most recent request.
    fn infer_move_parent(&mut self, ev: &TraceEvent, calling: &str, called: &str) {
        let called = called.trim();
        let mut best: Option<(bool, TxId)> = None;
        for &tx in self.open_tx.values() {
            let t = &self.transactions[tx.0];
            if t.op != Operation::Dimse(DimseOp::CMoveRq)
                || t.connection == ev.connection
                || t.move_destination.as_deref().map(str::trim) != Some(called)
                || self.events[t.request.0 as usize].ts > ev.ts
            {
                continue;
            }
            let from_scp = self
                .connection(t.connection)
                .and_then(|c| c.association()?.called_ae.as_deref())
                .is_some_and(|ae| ae.trim() == calling.trim());
            if best.is_none_or(|b| (from_scp, tx) > b) {
                best = Some((from_scp, tx));
            }
        }
        if let Some((_, tx)) = best {
            self.link_move(ev.connection, tx, false);
        }
    }

    /// A C-STORE-RQ naming its C-MOVE (Move Originator Message ID, and AE
    /// when present) settles which C-MOVE the association serves.
    fn confirm_move_parent(&mut self, ev: &TraceEvent, message_id: u16, originator: Option<&str>) {
        let current = self
            .connection(ev.connection)
            .and_then(|c| c.association()?.move_parent);
        if current.is_some_and(|l| l.confirmed) {
            return;
        }
        let matches = |s: &Self, tx: TxId| {
            let t = &s.transactions[tx.0];
            t.op == Operation::Dimse(DimseOp::CMoveRq)
                && t.message_id == u32::from(message_id)
                && t.connection != ev.connection
                && s.events[t.request.0 as usize].ts <= ev.ts
                && originator.is_none_or(|ae| {
                    s.connection(t.connection)
                        .and_then(|c| c.association()?.calling_ae.as_deref())
                        .is_none_or(|calling| calling.trim() == ae.trim())
                })
        };
        // The inferred parent, else a pending C-MOVE, else the latest one.
        let found = current
            .map(|l| l.tx)
            .filter(|&tx| matches(self, tx))
            .or_else(|| {
                self.open_tx
                    .values()
                    .copied()
                    .filter(|&tx| matches(self, tx))
                    .max()
            })
            .or_else(|| {
                (0..self.transactions.len())
                    .rev()
                    .map(TxId)
                    .find(|&tx| matches(self, tx))
            });
        if let Some(tx) = found {
            self.link_move(ev.connection, tx, true);
        }
    }

    fn link_move(&mut self, conn: ConnectionId, tx: TxId, confirmed: bool) {
        let i = self.conn_index[&conn];
        let Some(assoc) = self.connections[i].association_mut() else {
            return;
        };
        let previous = assoc.move_parent.replace(MoveLink { tx, confirmed });
        if let Some(prev) = previous.filter(|p| p.tx != tx) {
            self.transactions[prev.tx.0]
                .sub_associations
                .retain(|c| *c != conn);
        }
        let subs = &mut self.transactions[tx.0].sub_associations;
        if !subs.contains(&conn) {
            subs.push(conn);
        }
    }

    /// The C-MOVE transaction an association is a store sub-association of.
    pub fn move_parent(&self, conn: ConnectionId) -> Option<(&Transaction, bool)> {
        let link = self.connection(conn)?.association()?.move_parent?;
        Some((self.transactions.get(link.tx.0)?, link.confirmed))
    }

    /// `conn` and, recursively, the store sub-associations of its C-MOVEs.
    pub fn with_sub_associations(&self, conn: ConnectionId) -> Vec<ConnectionId> {
        let mut out = vec![conn];
        let mut i = 0;
        while i < out.len() {
            let c = out[i];
            for t in self.transactions.iter().filter(|t| t.connection == c) {
                for sub in &t.sub_associations {
                    if !out.contains(sub) {
                        out.push(*sub);
                    }
                }
            }
            i += 1;
        }
        out
    }

    /// The negotiation of an association: RQ, AC and the joined contexts.
    pub fn negotiation(&self, conn: ConnectionId) -> Negotiation<'_> {
        let assoc = self.connection(conn).and_then(|c| c.association());
        let rq = match assoc.and_then(|a| a.rq).and_then(|id| self.event(id)) {
            Some(TraceEvent {
                kind: EventKind::AssociateRq(rq),
                ..
            }) => Some(rq),
            _ => None,
        };
        let ac = match assoc.and_then(|a| a.ac).and_then(|id| self.event(id)) {
            Some(TraceEvent {
                kind: EventKind::AssociateAc(ac),
                ..
            }) => Some(ac),
            _ => None,
        };
        let unanswered = |p: &crate::model::ProposedContext| NegotiatedContext {
            id: p.id,
            abstract_syntax: p.abstract_syntax.clone(),
            proposed_ts: p.transfer_syntaxes.clone(),
            result: u8::MAX,
            accepted_ts: None,
        };
        let proposed = rq.map(|r| r.contexts.as_slice()).unwrap_or_default();
        let rows = match ac {
            Some(ac) => {
                let mut rows = ac.contexts.clone();
                // Proposed contexts the AC left out (a protocol violation).
                for p in proposed {
                    if !rows.iter().any(|r| r.id == p.id) {
                        rows.push(unanswered(p));
                    }
                }
                rows
            }
            None => proposed.iter().map(unanswered).collect(),
        };
        Negotiation { rq, ac, rows }
    }

    pub fn connections(&self) -> &[Connection] {
        &self.connections
    }

    pub fn connection(&self, id: ConnectionId) -> Option<&Connection> {
        self.conn_index.get(&id).map(|&i| &self.connections[i])
    }

    pub fn events(&self) -> &[TraceEvent] {
        &self.events
    }

    pub fn event(&self, id: EventId) -> Option<&TraceEvent> {
        self.events.get(id.0 as usize)
    }

    pub fn events_of(&self, conn: ConnectionId) -> impl Iterator<Item = &TraceEvent> {
        self.connection(conn)
            .into_iter()
            .flat_map(|c| c.event_ids.iter().map(|id| &self.events[id.0 as usize]))
    }

    pub fn transactions(&self) -> &[Transaction] {
        &self.transactions
    }

    /// The transaction a request, response or cancel belongs to.
    pub fn transaction_of(&self, event: EventId) -> Option<&Transaction> {
        let tx = (*self.event_tx.get(event.0 as usize)?)?;
        self.transactions.get(tx.0)
    }

    /// HTTP traffic by study, in order of first appearance.
    pub fn web_studies(&self) -> &[WebStudy] {
        &self.web_studies
    }

    /// The study an HTTP event is filed under (index into
    /// [`Self::web_studies`]).
    pub fn web_study_of(&self, event: EventId) -> Option<usize> {
        *self.event_web_study.get(event.0 as usize)?
    }

    /// What the captured bodies say about a study.
    pub fn study_info(&self, uid: &str) -> Option<&StudySeen> {
        self.study_info.get(uid)
    }

    /// `Halcyon^Schulung (HAL1) · CT, RTSTRUCT`, the study UID when no body
    /// named the patient, or *Searches and other requests*.
    pub fn web_study_label(&self, i: usize) -> String {
        let Some(s) = self.web_studies.get(i) else {
            return String::new();
        };
        let Some(uid) = &s.study_uid else {
            return "Searches and other requests".to_owned();
        };
        let Some(info) = self.study_info(uid) else {
            return format!("Study {uid}");
        };
        let mut label = match (&info.patient_name, &info.patient_id) {
            (Some(n), Some(id)) => format!("{} ({id})", n.trim_end_matches('^')),
            (Some(n), None) => n.trim_end_matches('^').to_owned(),
            (None, Some(id)) => id.clone(),
            (None, None) => format!("Study {uid}"),
        };
        if !info.modalities.is_empty() {
            label += &format!(" · {}", info.modalities.join(", "));
        }
        label
    }

    pub fn pipeline_stats(&self) -> &PipelineStats {
        &self.pipeline
    }

    pub fn stats(&self) -> &StoreStats {
        &self.stats
    }

    pub fn budget_exceeded(&self) -> bool {
        self.budget_exceeded
    }

    /// The source has ended (or the session stopped).
    pub fn finished(&self) -> bool {
        self.finished
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}
