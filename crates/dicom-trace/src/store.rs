//! [`TraceStore`]: the decoded trace as the UI sees it — connections with
//! their association state, numbered events, and request/response
//! transactions. Ported from `dicom-trace`'s `EventStore`; the store now
//! creates associations itself (D8) and pairs responses with requests.

use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use crate::describe::{StatusCategory, describe_status};
use crate::model::{
    AssociateAc, AssociateRq, ConnectionId, ConnectionMeta, DatasetStorage, DimseMessage, DimseOp,
    Direction, EventBatch, EventId, EventKind, NegotiatedContext, PipelineStats, TraceEvent,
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

/// Protocol-specific part of a connection. P4 adds `Http`.
#[derive(Debug, Clone)]
pub enum ConnectionBody {
    Dimse(Association),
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
    pub fn association(&self) -> &Association {
        match &self.body {
            ConnectionBody::Dimse(a) => a,
        }
    }

    fn association_mut(&mut self) -> &mut Association {
        match &mut self.body {
            ConnectionBody::Dimse(a) => a,
        }
    }
}

/// A request and everything that answered it.
#[derive(Debug, Clone)]
pub struct Transaction {
    pub id: TxId,
    pub connection: ConnectionId,
    pub request: EventId,
    pub op: DimseOp,
    pub message_id: u16,
    /// Pending responses and the final one, in order.
    pub responses: Vec<EventId>,
    pub cancel: Option<EventId>,
    pub final_status: Option<u16>,
    /// Request → final response.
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
        self.conn_index.insert(meta.id, self.connections.len());
        self.connections.push(Connection {
            meta,
            body: ConnectionBody::Dimse(Association {
                calling_ae: None,
                called_ae: None,
                state,
                rq: None,
                ac: None,
                contexts: Vec::new(),
                desynced: false,
                move_parent: None,
            }),
            event_ids: Vec::new(),
            stats: ConnectionStats::default(),
        });
    }

    fn conn_mut(&mut self, ev: &TraceEvent) -> &mut Connection {
        if !self.conn_index.contains_key(&ev.connection) {
            // The pipeline always announces a connection before its events;
            // tolerate a caller that doesn't.
            let unspecified = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0);
            self.add_connection(ConnectionMeta {
                id: ev.connection,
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
        let assoc = conn.association_mut();
        let mut tx = None;
        match &ev.kind {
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
            EventKind::Desync { .. } => assoc.desynced = true,
            EventKind::ProtocolError { .. } => {}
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
        }
        self.event_tx.push(tx);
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
                op,
                message_id,
                responses: Vec::new(),
                cancel: None,
                final_status: None,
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
        let t = &mut self.transactions[tx.0];
        t.responses.push(ev.id);
        if !pending {
            t.final_status = status;
            t.rtt = ev.ts.duration_since(request_ts).ok();
            self.open_tx.remove(&key);
        }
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
            if t.op != DimseOp::CMoveRq
                || t.connection == ev.connection
                || t.move_destination.as_deref().map(str::trim) != Some(called)
                || self.events[t.request.0 as usize].ts > ev.ts
            {
                continue;
            }
            let from_scp = self
                .connection(t.connection)
                .and_then(|c| c.association().called_ae.as_deref())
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
            .and_then(|c| c.association().move_parent);
        if current.is_some_and(|l| l.confirmed) {
            return;
        }
        let matches = |s: &Self, tx: TxId| {
            let t = &s.transactions[tx.0];
            t.op == DimseOp::CMoveRq
                && t.message_id == message_id
                && t.connection != ev.connection
                && s.events[t.request.0 as usize].ts <= ev.ts
                && originator.is_none_or(|ae| {
                    s.connection(t.connection)
                        .and_then(|c| c.association().calling_ae.as_deref())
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
        let assoc = self.connections[i].association_mut();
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
        let link = self.connection(conn)?.association().move_parent?;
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
        let assoc = self.connection(conn).map(|c| c.association());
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
