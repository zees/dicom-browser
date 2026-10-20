//! Exports of a decoded trace (plan-65 §8): the packets of chosen
//! connections as pcapng, the event table and C-FIND / QIDO-RS matches as
//! CSV, the captured instances (C-STORE and DICOMweb) as Part-10 files, and
//! a text report of one association or HTTP connection.
//!
//! The text exports return a `String`; the caller decides where it goes.
//! Writing packets and instances does file I/O and belongs on a worker
//! thread.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use dicom_core::Tag;
use dicom_core::dictionary::DataDictionary as _;
use dicom_core::value::Value;
use dicom_dictionary_std::StandardDataDictionary;

use dicom_object::InMemDicomObject;

use crate::describe::{describe_status, pc_result_name, uid_name, user_identity_kind_name};
use crate::model::{
    ConnectionId, DatasetRef, DatasetStorage, DimseOp, Direction, EventId, EventKind, Protocol,
    TraceEvent, UserInfo,
};
use crate::pcapng::PcapNgSink;
use crate::reassembly::slice_tcp;
use crate::source::{Next, PacketSource, RawPacket, SourceError};
use crate::stats::secs_between;
use crate::store::{AssociationState, TraceStore};

/// What part of the trace an export covers.
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    All,
    /// These connections (an association with its C-MOVE sub-associations).
    Connections(&'a [ConnectionId]),
    /// These events, sorted (the HTTP traffic of one study).
    Events(&'a [EventId]),
}

impl Scope<'_> {
    pub fn contains(&self, ev: &TraceEvent) -> bool {
        match self {
            Scope::All => true,
            Scope::Connections(c) => c.contains(&ev.connection),
            Scope::Events(e) => e.binary_search(&ev.id).is_ok(),
        }
    }
}

// ---------------------------------------------------------------------------
// CSV
// ---------------------------------------------------------------------------

/// One CSV field, quoted when it has to be (RFC 4180).
fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

fn csv_row(out: &mut String, fields: impl IntoIterator<Item = impl AsRef<str>>) {
    let row: Vec<String> = fields.into_iter().map(|f| csv_field(f.as_ref())).collect();
    out.push_str(&row.join(","));
    out.push_str("\r\n");
}

/// `2023-11-14T22:13:20.123456Z`.
pub fn utc_timestamp(ts: SystemTime) -> String {
    let d = ts.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs();
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60,
        d.subsec_micros()
    )
}

/// The given events (the table's filtered rows), one CSV row each.
pub fn events_csv(store: &TraceStore, ids: &[EventId]) -> String {
    let mut out = String::new();
    csv_row(
        &mut out,
        [
            "event",
            "time_utc",
            "seconds",
            "association",
            "calling_ae",
            "called_ae",
            "direction",
            "from",
            "to",
            "operation",
            "message_id",
            "responds_to",
            "status_code",
            "status",
            "sop_class_uid",
            "sop_class",
            "sop_instance_uid",
            "details",
            "rtt_ms",
        ],
    );
    let origin = store.events().first().map(|e| e.ts);
    for ev in ids.iter().filter_map(|id| store.event(*id)) {
        let conn = store.connection(ev.connection);
        let assoc = conn.and_then(|c| c.association());
        let http = conn.is_some_and(|c| c.meta.protocol == Protocol::Http);
        let (from, to) = endpoints(store, ev);
        let msg = match &ev.kind {
            EventKind::Dimse(m) => Some(m.as_ref()),
            _ => None,
        };
        let number = ev.kind.message_number();
        let opt = |v: Option<u32>| v.map(|v| v.to_string()).unwrap_or_default();
        let status = ev.kind.status();
        let sop_class = msg.and_then(|m| m.command.sop_class()).unwrap_or_default();
        let sop_instance = match &ev.kind {
            EventKind::Dimse(m) => m.command.sop_instance(),
            EventKind::HttpRequest(r) => r.resource.instance.as_deref(),
            _ => None,
        };
        let rtt = store
            .transaction_of(ev.id)
            .filter(|t| t.responses.last() == Some(&ev.id) && t.final_status.is_some())
            .and_then(|t| t.rtt)
            .map(|d| format!("{:.3}", d.as_secs_f64() * 1e3))
            .unwrap_or_default();
        csv_row(
            &mut out,
            [
                ev.id.0.to_string(),
                utc_timestamp(ev.ts),
                origin
                    .map(|o| format!("{:.6}", secs_between(o, ev.ts)))
                    .unwrap_or_default(),
                ev.connection.0.to_string(),
                assoc.and_then(|a| a.calling_ae.clone()).unwrap_or_default(),
                assoc.and_then(|a| a.called_ae.clone()).unwrap_or_default(),
                match (ev.direction, http) {
                    (Direction::ClientToServer, false) => "requestor->acceptor".to_owned(),
                    (Direction::ServerToClient, false) => "acceptor->requestor".to_owned(),
                    (Direction::ClientToServer, true) => "client->server".to_owned(),
                    (Direction::ServerToClient, true) => "server->client".to_owned(),
                },
                from,
                to,
                ev.kind.label(),
                opt(number.filter(|(_, answers)| !answers).map(|(n, _)| n)),
                opt(number.filter(|(_, answers)| *answers).map(|(n, _)| n)),
                status.as_ref().map(|(c, _)| c.clone()).unwrap_or_default(),
                status.map(|(_, i)| i.text).unwrap_or_default(),
                sop_class.to_owned(),
                uid_name(sop_class).unwrap_or_default().to_owned(),
                sop_instance.unwrap_or_default().to_owned(),
                ev.kind.details(),
                rtt,
            ],
        );
    }
    out
}

fn endpoints(store: &TraceStore, ev: &TraceEvent) -> (String, String) {
    match store.connection(ev.connection) {
        Some(c) => {
            let (a, b) = (c.meta.client.to_string(), c.meta.server.to_string());
            match ev.direction {
                Direction::ClientToServer => (a, b),
                Direction::ServerToClient => (b, a),
            }
        }
        None => Default::default(),
    }
}

/// Query matches of the given connections (all when `None`): C-FIND
/// pending responses and QIDO-RS results, one row per match, one column per
/// returned attribute. Sequences are shown by their item count.
pub fn query_results_csv(store: &TraceStore, scope: Scope) -> String {
    struct Row<'a> {
        ev: &'a TraceEvent,
        request: Option<EventId>,
        number: Option<u32>,
        status: String,
        values: BTreeMap<Tag, String>,
    }
    let mut rows: Vec<Row> = Vec::new();
    let mut tags = BTreeSet::new();
    for ev in store.events() {
        if !scope.contains(ev) {
            continue;
        }
        let request = store.transaction_of(ev.id).map(|t| t.request);
        match &ev.kind {
            EventKind::Dimse(m) if m.op == DimseOp::CFindRsp => {
                let Some(ds) = &m.dataset else {
                    continue;
                };
                let values = match ds.load() {
                    Ok(obj) => object_values(&obj),
                    Err(err) => {
                        log::debug!("trace: C-FIND match #{} not exported: {err}", ev.id.0);
                        BTreeMap::new()
                    }
                };
                tags.extend(values.keys().copied());
                rows.push(Row {
                    ev,
                    request,
                    number: m.responds_to.map(u32::from),
                    status: m.status.map(|c| format!("{c:04X}")).unwrap_or_default(),
                    values,
                });
            }
            EventKind::HttpResponse(r) if r.service.is_qido() => {
                let Some(parsed) = r.body.content.dicom_json() else {
                    continue;
                };
                let objects = parsed.unwrap_or_else(|err| {
                    log::debug!("trace: QIDO-RS matches #{} not exported: {err}", ev.id.0);
                    Vec::new()
                });
                for obj in objects {
                    let values = object_values(&obj);
                    tags.extend(values.keys().copied());
                    rows.push(Row {
                        ev,
                        request,
                        number: r.seq,
                        status: r.status.to_string(),
                        values,
                    });
                }
            }
            _ => {}
        }
    }
    let mut out = String::new();
    let mut header = vec![
        "event".to_owned(),
        "connection".to_owned(),
        "request_event".to_owned(),
        "operation".to_owned(),
        "message_id".to_owned(),
        "status".to_owned(),
    ];
    header.extend(tags.iter().map(|t| tag_column(*t)));
    csv_row(&mut out, &header);
    for row in rows {
        let mut fields = vec![
            row.ev.id.0.to_string(),
            row.ev.connection.0.to_string(),
            row.request.map(|r| r.0.to_string()).unwrap_or_default(),
            row.ev.kind.label(),
            row.number.map(|v| v.to_string()).unwrap_or_default(),
            row.status,
        ];
        fields.extend(
            tags.iter()
                .map(|t| row.values.get(t).cloned().unwrap_or_default()),
        );
        csv_row(&mut out, &fields);
    }
    out
}

/// A dataset's top-level attributes as text.
fn object_values(obj: &InMemDicomObject) -> BTreeMap<Tag, String> {
    obj.iter()
        .map(|e| {
            let text = match e.value() {
                Value::Sequence(seq) => format!("({} items)", seq.items().len()),
                Value::PixelSequence(_) => "(encapsulated data)".to_owned(),
                Value::Primitive(_) => e
                    .to_str()
                    .map(|s| s.trim_end_matches(['\0', ' ']).to_owned())
                    .unwrap_or_default(),
            };
            (e.header().tag, text)
        })
        .collect()
}

/// `PatientName (0010,0010)`.
fn tag_column(tag: Tag) -> String {
    match StandardDataDictionary.by_tag(tag) {
        Some(e) => format!("{} ({:04X},{:04X})", e.alias, tag.0, tag.1),
        None => format!("({:04X},{:04X})", tag.0, tag.1),
    }
}

// ---------------------------------------------------------------------------
// Text report
// ---------------------------------------------------------------------------

/// A plain-text report of one connection — for an association the
/// negotiation and parameters, for HTTP the exchanges; every operation
/// with its decoded status — for pasting into a ticket. User identity and
/// credential header values are never included.
pub fn connection_report(store: &TraceStore, conn: ConnectionId) -> String {
    let Some(c) = store.connection(conn) else {
        return String::new();
    };
    let Some(a) = c.association() else {
        return http_report(store, c);
    };
    let mut r = String::new();
    let ae = |v: &Option<String>| v.clone().unwrap_or_else(|| "?".to_owned());
    let _ = writeln!(
        r,
        "DICOM association #{}: {} -> {}",
        conn.0,
        ae(&a.calling_ae),
        ae(&a.called_ae)
    );
    let _ = writeln!(
        r,
        "Requestor {}  ->  acceptor {}{}",
        c.meta.client,
        c.meta.server,
        if c.meta.roles_guessed {
            "  (roles guessed)"
        } else {
            ""
        }
    );
    let _ = writeln!(r, "Opened:   {}", utc_timestamp(c.meta.opened_at));
    match c.meta.closed {
        Some((t, reason)) => {
            let _ = writeln!(
                r,
                "Closed:   {} ({}), after {:.3} s",
                utc_timestamp(t),
                reason.describe(),
                secs_between(c.meta.opened_at, t)
            );
        }
        None => {
            let _ = writeln!(r, "Closed:   still open");
        }
    }
    let state = match a.state {
        AssociationState::Unknown => "unknown (capture joined mid-association)",
        AssociationState::Requested => "requested, not answered",
        AssociationState::Accepted => "accepted, not released",
        AssociationState::Rejected => "rejected",
        AssociationState::Released => "released",
        AssociationState::Aborted => "aborted",
    };
    let _ = writeln!(r, "Outcome:  {state}");
    let _ = writeln!(
        r,
        "Bytes:    {} requestor->acceptor, {} acceptor->requestor",
        c.meta.bytes[0], c.meta.bytes[1]
    );
    if c.meta.joined_mid_stream {
        let _ = writeln!(
            r,
            "Note:     the capture started after the connection opened"
        );
    }
    if c.meta.gaps > 0 || a.desynced {
        let _ = writeln!(
            r,
            "WARNING:  {} capture gaps, {} bytes missing; decoding resynced after each",
            c.meta.gaps, c.meta.bytes_missing
        );
    }
    if let Some((t, confirmed)) = store.move_parent(conn) {
        let _ = writeln!(
            r,
            "C-MOVE:   store sub-association of C-MOVE message {} on association #{} ({})",
            t.message_id,
            t.connection.0,
            if confirmed {
                "confirmed by Move Originator"
            } else {
                "inferred from the Move Destination"
            }
        );
    }

    let n = store.negotiation(conn);
    let _ = writeln!(r, "\nPresentation contexts");
    for row in &n.rows {
        let result = match (row.result, n.ac.is_some()) {
            (u8::MAX, false) => "no answer captured",
            (u8::MAX, true) => "missing from A-ASSOCIATE-AC",
            (code, _) => pc_result_name(code),
        };
        let abs = if row.abstract_syntax.is_empty() {
            "(A-ASSOCIATE-RQ not captured)".to_owned()
        } else {
            uid_text(&row.abstract_syntax)
        };
        let _ = writeln!(r, "  [{}] {abs}", row.id);
        let _ = writeln!(r, "        result: {result}");
        if let Some(ts) = &row.accepted_ts {
            let _ = writeln!(r, "        accepted: {}", uid_text(ts));
        }
        if !row.proposed_ts.is_empty() {
            let proposed: Vec<String> = row.proposed_ts.iter().map(|t| uid_text(t)).collect();
            let _ = writeln!(r, "        proposed: {}", proposed.join("; "));
        }
    }
    if n.rows.is_empty() {
        let _ = writeln!(r, "  (no negotiation captured)");
    }

    if n.rq.is_some() || n.ac.is_some() {
        let _ = writeln!(r, "\nParameters (requestor | acceptor)");
        let users = (n.rq.map(|x| &x.user), n.ac.map(|x| &x.user));
        let both = |f: &dyn Fn(&UserInfo) -> String| {
            format!(
                "{} | {}",
                users.0.map(f).unwrap_or_else(|| "-".into()),
                users.1.map(f).unwrap_or_else(|| "-".into())
            )
        };
        let _ = writeln!(
            r,
            "  Max PDU length:       {}",
            both(&|u| match u.max_pdu_length {
                Some(0) => "unlimited".into(),
                Some(v) => v.to_string(),
                None => "not sent".into(),
            })
        );
        let _ = writeln!(
            r,
            "  Implementation class: {}",
            both(&|u| u.implementation_class_uid.clone().unwrap_or_default())
        );
        let _ = writeln!(
            r,
            "  Implementation name:  {}",
            both(&|u| u.implementation_version_name.clone().unwrap_or_default())
        );
        let _ = writeln!(
            r,
            "  Async operations:     {}",
            both(&|u| u
                .async_ops
                .map(|(i, p)| format!("{i}/{p}"))
                .unwrap_or_else(|| "synchronous".into()))
        );
        if let Some(id) = n.rq.and_then(|x| x.user.user_identity.as_ref()) {
            let _ = writeln!(
                r,
                "  User identity:        {} (values not included)",
                user_identity_kind_name(id.kind)
            );
        }
        for (side, note) in [
            ("requestor", n.rq.and_then(|x| x.lenient_note.as_deref())),
            ("acceptor", n.ac.and_then(|x| x.lenient_note.as_deref())),
        ] {
            if let Some(note) = note {
                let _ = writeln!(r, "  Decoding note ({side}): {note}");
            }
        }
    }

    let _ = writeln!(r, "\nMessages");
    let origin = c.meta.opened_at;
    for ev in store.events_of(conn) {
        let mut line = message_line(origin, ev);
        if let EventKind::Dimse(m) = &ev.kind
            && let Some(class) = m.command.sop_class()
        {
            line += &format!("  {}", uid_name(class).unwrap_or(class));
        }
        let details = ev.kind.details();
        if !details.is_empty() {
            line += &format!("  {details}");
        }
        line += &rtt_note(store, ev.id);
        let _ = writeln!(r, "{}", line.trim_end());
    }
    let subs: Vec<String> = store
        .transactions()
        .iter()
        .filter(|t| t.connection == conn)
        .flat_map(|t| t.sub_associations.iter().map(|s| format!("#{}", s.0)))
        .collect();
    if !subs.is_empty() {
        let _ = writeln!(r, "\nC-MOVE store sub-associations: {}", subs.join(", "));
    }
    let _ = writeln!(
        r,
        "\nSummary: {} requests, {} failed, {} with warnings",
        c.stats.requests, c.stats.failed, c.stats.warnings
    );
    r
}

/// `  1.234s -> #12     C-FIND-RQ id=3  Success (0000H)`.
fn message_line(origin: SystemTime, ev: &TraceEvent) -> String {
    let dir = match ev.direction {
        Direction::ClientToServer => "->",
        Direction::ServerToClient => "<-",
    };
    let mut line = format!(
        "  {:>9.3}s {dir} #{:<6} {}",
        secs_between(origin, ev.ts),
        ev.id.0,
        ev.kind.label()
    );
    match ev.kind.message_number() {
        Some((n, true)) => line += &format!(" re={n}"),
        Some((n, false)) => line += &format!(" id={n}"),
        None => {}
    }
    if let Some((_, info)) = ev.kind.status() {
        line += &format!("  {}", info.text);
    }
    line
}

/// `  (rtt 12.3 ms)` on a final response.
fn rtt_note(store: &TraceStore, id: EventId) -> String {
    store
        .transaction_of(id)
        .filter(|t| t.responses.last() == Some(&id) && t.final_status.is_some())
        .and_then(|t| t.rtt)
        .map(|rtt| format!("  (rtt {:.1} ms)", rtt.as_secs_f64() * 1e3))
        .unwrap_or_default()
}

/// The report of an HTTP connection: endpoints, then every request and
/// response with its status, body and (for STOW-RS) per-instance outcome.
fn http_report(store: &TraceStore, c: &crate::store::Connection) -> String {
    let mut r = String::new();
    let h = c.http().cloned().unwrap_or_default();
    let _ = writeln!(r, "HTTP connection {}", c.label());
    let _ = writeln!(
        r,
        "Client {}  ->  server {}{}",
        c.meta.client,
        c.meta.server,
        if c.meta.roles_guessed {
            "  (roles guessed)"
        } else {
            ""
        }
    );
    for (name, value) in [
        ("User agent", &h.user_agent),
        ("Server", &h.server_software),
    ] {
        if let Some(v) = value {
            let _ = writeln!(r, "{name}:{} {v}", " ".repeat(10 - name.len()));
        }
    }
    let _ = writeln!(r, "Opened:     {}", utc_timestamp(c.meta.opened_at));
    match c.meta.closed {
        Some((t, reason)) => {
            let _ = writeln!(
                r,
                "Closed:     {} ({}), after {:.3} s",
                utc_timestamp(t),
                reason.describe(),
                secs_between(c.meta.opened_at, t)
            );
        }
        None => {
            let _ = writeln!(r, "Closed:     still open");
        }
    }
    let _ = writeln!(
        r,
        "Bytes:      {} client->server, {} server->client",
        c.meta.bytes[0], c.meta.bytes[1]
    );
    if c.meta.joined_mid_stream {
        let _ = writeln!(
            r,
            "Note:       the capture started after the connection opened"
        );
    }
    if c.meta.gaps > 0 || h.desynced {
        let _ = writeln!(
            r,
            "WARNING:    {} capture gaps, {} bytes missing",
            c.meta.gaps, c.meta.bytes_missing
        );
    }
    let _ = writeln!(r, "\nExchanges (credential header values not included)");
    let events: Vec<&TraceEvent> = store.events_of(c.meta.id).collect();
    exchange_lines(&mut r, store, c.meta.opened_at, &events, false);
    let _ = writeln!(
        r,
        "\nSummary: {} requests, {} failed, {} with warnings",
        c.stats.requests, c.stats.failed, c.stats.warnings
    );
    r
}

/// The report of one study's HTTP traffic across its connections.
pub fn study_report(store: &TraceStore, study: usize) -> String {
    let Some(s) = store.web_studies().get(study) else {
        return String::new();
    };
    let mut r = String::new();
    let _ = writeln!(r, "DICOMweb traffic: {}", store.web_study_label(study));
    if let Some(uid) = &s.study_uid {
        let _ = writeln!(r, "Study Instance UID: {uid}");
    }
    let conns: Vec<String> = s
        .connections
        .iter()
        .filter_map(|c| store.connection(*c))
        .map(|c| format!("{} ({} -> {})", c.label(), c.meta.client, c.meta.server))
        .collect();
    let _ = writeln!(r, "Connections: {}", conns.join(", "));
    if s.desynced {
        let _ = writeln!(
            r,
            "WARNING:    packets of this traffic are missing from the capture"
        );
    }
    let _ = writeln!(r, "\nExchanges (credential header values not included)");
    let events: Vec<&TraceEvent> = s.events.iter().filter_map(|e| store.event(*e)).collect();
    exchange_lines(&mut r, store, s.first_seen, &events, true);
    let _ = writeln!(
        r,
        "\nSummary: {} requests, {} failed, {} with warnings",
        s.requests, s.failed, s.warnings
    );
    r
}

/// One line per HTTP event, with body problems and STOW-RS failures;
/// `with_connection` names the connection on each line.
fn exchange_lines(
    r: &mut String,
    store: &TraceStore,
    origin: SystemTime,
    events: &[&TraceEvent],
    with_connection: bool,
) {
    for &ev in events {
        let mut line = message_line(origin, ev);
        if with_connection {
            line += &format!("  [conn #{}]", ev.connection.0);
        }
        match &ev.kind {
            EventKind::HttpRequest(req) => line += &format!("  {} {}", req.method, req.target),
            EventKind::HttpResponse(resp) if resp.seq.is_none() => {
                line += "  (request not captured)"
            }
            _ => {}
        }
        let details = match &ev.kind {
            EventKind::HttpRequest(req) => req.body.summary(),
            _ => ev.kind.details(),
        };
        if !details.is_empty() {
            line += &format!("  {details}");
        }
        line += &rtt_note(store, ev.id);
        let _ = writeln!(r, "{}", line.trim_end());
        let (body, stow) = match &ev.kind {
            EventKind::HttpRequest(req) => (Some(&req.body), None),
            EventKind::HttpResponse(resp) => (Some(&resp.body), resp.stow.as_ref()),
            _ => (None, None),
        };
        if let Some(p) = body.and_then(|b| b.problem.as_deref()) {
            let _ = writeln!(r, "             body problem: {p}");
        }
        if let Some(s) = stow {
            for i in &s.failed {
                let _ = writeln!(
                    r,
                    "             failed: {}  {}",
                    i.sop_instance.as_deref().unwrap_or("?"),
                    i.reason
                        .map(|c| describe_status(DimseOp::CStoreRsp, c).text)
                        .unwrap_or_default()
                );
            }
        }
    }
}

/// `Name (uid)` or the bare UID.
fn uid_text(uid: &str) -> String {
    match uid_name(uid) {
        Some(name) => format!("{name} ({uid})"),
        None => uid.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Packets
// ---------------------------------------------------------------------------

/// Which captured packets belong to a set of associations: both endpoints
/// of the connection, from its opening until the next connection on the same
/// address pair opened (late ACKs after the close still belong to it).
pub struct PacketSelector {
    windows: HashMap<AddressPair, Vec<Window>>,
}

/// A connection's endpoints, lower address first.
type AddressPair = (SocketAddr, SocketAddr);
/// From the connection's opening until the next one on its address pair.
type Window = (SystemTime, Option<SystemTime>);

impl PacketSelector {
    pub fn new(store: &TraceStore, conns: &[ConnectionId]) -> Self {
        let key = |a: SocketAddr, b: SocketAddr| if a <= b { (a, b) } else { (b, a) };
        // Every connection on an address pair bounds the one before it,
        // selected or not.
        let mut opened: HashMap<AddressPair, Vec<SystemTime>> = HashMap::new();
        for c in store.connections() {
            opened
                .entry(key(c.meta.client, c.meta.server))
                .or_default()
                .push(c.meta.opened_at);
        }
        for v in opened.values_mut() {
            v.sort();
        }
        let mut windows: HashMap<_, Vec<_>> = HashMap::new();
        for c in conns.iter().filter_map(|id| store.connection(*id)) {
            let k = key(c.meta.client, c.meta.server);
            let start = c.meta.opened_at;
            let end = opened[&k].iter().copied().find(|t| *t > start);
            windows.entry(k).or_default().push((start, end));
        }
        Self { windows }
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    pub fn matches(&self, p: &RawPacket) -> bool {
        let Some(tcp) = slice_tcp(p) else {
            return false;
        };
        let k = if tcp.src <= tcp.dst {
            (tcp.src, tcp.dst)
        } else {
            (tcp.dst, tcp.src)
        };
        self.windows.get(&k).is_some_and(|w| {
            w.iter()
                .any(|(start, end)| p.ts >= *start && end.is_none_or(|e| p.ts < e))
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PacketExport {
    pub read: u64,
    pub written: u64,
}

/// Copies the packets `selector` accepts from `source` (the capture file
/// re-read, or a live capture's recording) to `out` as pcapng.
pub fn export_pcapng(
    source: &mut dyn PacketSource,
    out: impl Write,
    selector: &PacketSelector,
) -> Result<PacketExport, SourceError> {
    let mut sink = PcapNgSink::new(out)?;
    let mut n = PacketExport::default();
    loop {
        match source.next()? {
            Next::Packet(p) => {
                n.read += 1;
                if selector.matches(&p) {
                    sink.write(&p)?;
                    n.written += 1;
                }
            }
            Next::Idle => {}
            Next::End => break,
        }
    }
    sink.flush()?;
    Ok(n)
}

// ---------------------------------------------------------------------------
// Instances
// ---------------------------------------------------------------------------

/// A captured instance: a C-STORE dataset, or an `application/dicom` body
/// or part of a DICOMweb request or response.
#[derive(Debug, Clone)]
pub struct CapturedInstance {
    pub event: EventId,
    pub dataset: DatasetRef,
    pub sop_class: Option<String>,
    pub sop_instance: Option<String>,
}

/// Every captured instance of the given connections (all when `None`).
pub fn captured_instances(store: &TraceStore, scope: Scope) -> Vec<CapturedInstance> {
    let mut out = Vec::new();
    for ev in store.events() {
        if !scope.contains(ev) {
            continue;
        }
        let body = match &ev.kind {
            EventKind::Dimse(m) if m.op == DimseOp::CStoreRq => {
                out.extend(m.dataset.clone().map(|dataset| CapturedInstance {
                    event: ev.id,
                    dataset,
                    sop_class: m.command.affected_sop_class.clone(),
                    sop_instance: m.command.affected_sop_instance.clone(),
                }));
                continue;
            }
            EventKind::HttpRequest(r) => &r.body,
            EventKind::HttpResponse(r) => &r.body,
            _ => continue,
        };
        out.extend(
            body.instances()
                .into_iter()
                .map(|d| CapturedInstance::of_part(ev.id, d)),
        );
    }
    out
}

impl CapturedInstance {
    /// A DICOMweb instance: its UIDs come from its own file meta, kept in
    /// the summary.
    pub fn of_part(event: EventId, dataset: &DatasetRef) -> Self {
        let summary = |tag: Tag| {
            dataset
                .summary
                .iter()
                .find(|(t, _)| *t == tag)
                .map(|(_, v)| v.clone())
        };
        Self {
            event,
            sop_class: summary(Tag(0x0008, 0x0016)),
            sop_instance: summary(Tag(0x0008, 0x0018)),
            dataset: dataset.clone(),
        }
    }
}

#[derive(Debug, Default)]
pub struct SaveReport {
    pub saved: Vec<PathBuf>,
    /// (instance, error)
    pub failed: Vec<(String, String)>,
}

/// Writes each instance as `<SOP Instance UID>.dcm` into `dir` (a numbered
/// suffix when the name is taken). Spilled instances are copied as they
/// are; in-memory ones get a File Meta built from the negotiated transfer
/// syntax. Each file appears under its final name only when complete.
pub fn save_instances(instances: &[CapturedInstance], dir: &Path) -> SaveReport {
    let mut report = SaveReport::default();
    for inst in instances {
        let label = inst
            .sop_instance
            .clone()
            .unwrap_or_else(|| format!("event #{}", inst.event.0));
        match save_one(inst, dir) {
            Ok(path) => report.saved.push(path),
            Err(e) => report.failed.push((label, e)),
        }
    }
    report
}

fn save_one(inst: &CapturedInstance, dir: &Path) -> Result<PathBuf, String> {
    let stem: String = inst
        .sop_instance
        .as_deref()
        .map(|u| u.trim_end_matches(['\0', ' ']))
        .filter(|u| !u.is_empty())
        .map(|u| {
            u.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect()
        })
        .unwrap_or_else(|| format!("instance-{}", inst.event.0));
    let mut target = dir.join(format!("{stem}.dcm"));
    let mut n = 2;
    while target.exists() {
        target = dir.join(format!("{stem}-{n}.dcm"));
        n += 1;
    }
    let part = target.with_extension("dcm.part");
    let written = match &inst.dataset.storage {
        DatasetStorage::Spilled(src) => std::fs::copy(src, &part)
            .map(|_| ())
            .map_err(|e| e.to_string()),
        DatasetStorage::InMemory(_) => inst
            .dataset
            .load_file(inst.sop_class.as_deref(), inst.sop_instance.as_deref())
            .and_then(|f| f.write_to_file(&part).map_err(|e| e.to_string())),
    };
    let result = written.and_then(|()| std::fs::rename(&part, &target).map_err(|e| e.to_string()));
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result.map(|()| target)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn csv_quoting() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }

    #[test]
    fn utc_timestamps() {
        let t = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
        assert_eq!(utc_timestamp(t), "2023-11-14T22:13:20.123456Z");
        assert_eq!(utc_timestamp(UNIX_EPOCH), "1970-01-01T00:00:00.000000Z");
        // A leap day.
        let t = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(utc_timestamp(t), "2000-02-29T00:00:00.000000Z");
    }
}
