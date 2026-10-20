//! Exports of a decoded trace (plan-65 §8): the packets of chosen
//! associations as pcapng, the event table and C-FIND matches as CSV, the
//! captured instances as Part-10 files, and a text report of one
//! association.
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

use crate::describe::{describe_status, pc_result_name, uid_name, user_identity_kind_name};
use crate::model::{
    ConnectionId, DatasetRef, DatasetStorage, DimseOp, Direction, EventId, EventKind, TraceEvent,
    UserInfo,
};
use crate::pcapng::PcapNgSink;
use crate::reassembly::slice_tcp;
use crate::source::{Next, PacketSource, RawPacket, SourceError};
use crate::stats::secs_between;
use crate::store::{AssociationState, TraceStore};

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
        let assoc = conn.map(|c| c.association());
        let (from, to) = endpoints(store, ev);
        let msg = match &ev.kind {
            EventKind::Dimse(m) => Some(m.as_ref()),
            _ => None,
        };
        let opt = |v: Option<u16>| v.map(|v| v.to_string()).unwrap_or_default();
        let sop_class = msg.and_then(|m| m.command.sop_class()).unwrap_or_default();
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
                match ev.direction {
                    Direction::ClientToServer => "requestor->acceptor".to_owned(),
                    Direction::ServerToClient => "acceptor->requestor".to_owned(),
                },
                from,
                to,
                ev.kind.label(),
                opt(msg.and_then(|m| m.message_id)),
                opt(msg.and_then(|m| m.responds_to)),
                msg.and_then(|m| m.status)
                    .map(|c| format!("{c:04X}"))
                    .unwrap_or_default(),
                msg.and_then(|m| Some(describe_status(m.op, m.status?).text))
                    .unwrap_or_default(),
                sop_class.to_owned(),
                uid_name(sop_class).unwrap_or_default().to_owned(),
                msg.and_then(|m| m.command.sop_instance())
                    .unwrap_or_default()
                    .to_owned(),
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

/// C-FIND matches of the given associations (all when `None`), one row per
/// pending response, one column per returned attribute. Sequences are
/// shown by their item count.
pub fn find_results_csv(store: &TraceStore, scope: Option<&[ConnectionId]>) -> String {
    let mut rows: Vec<(&TraceEvent, Option<EventId>, BTreeMap<Tag, String>)> = Vec::new();
    let mut tags = BTreeSet::new();
    for ev in store.events() {
        if scope.is_some_and(|s| !s.contains(&ev.connection)) {
            continue;
        }
        let EventKind::Dimse(m) = &ev.kind else {
            continue;
        };
        if m.op != DimseOp::CFindRsp {
            continue;
        }
        let Some(ds) = &m.dataset else {
            continue;
        };
        let mut values = BTreeMap::new();
        match ds.load() {
            Ok(obj) => {
                for e in obj.iter() {
                    let text = match e.value() {
                        Value::Sequence(seq) => format!("({} items)", seq.items().len()),
                        Value::PixelSequence(_) => "(encapsulated data)".to_owned(),
                        Value::Primitive(_) => e
                            .to_str()
                            .map(|s| s.trim_end_matches(['\0', ' ']).to_owned())
                            .unwrap_or_default(),
                    };
                    tags.insert(e.header().tag);
                    values.insert(e.header().tag, text);
                }
            }
            Err(err) => log::debug!("trace: C-FIND match #{} not exported: {err}", ev.id.0),
        }
        let request = store.transaction_of(ev.id).map(|t| t.request);
        rows.push((ev, request, values));
    }
    let mut out = String::new();
    let mut header = vec![
        "event".to_owned(),
        "association".to_owned(),
        "request_event".to_owned(),
        "message_id".to_owned(),
        "status".to_owned(),
    ];
    header.extend(tags.iter().map(|t| tag_column(*t)));
    csv_row(&mut out, &header);
    for (ev, request, values) in rows {
        let EventKind::Dimse(m) = &ev.kind else {
            continue;
        };
        let mut fields = vec![
            ev.id.0.to_string(),
            ev.connection.0.to_string(),
            request.map(|r| r.0.to_string()).unwrap_or_default(),
            m.responds_to.map(|v| v.to_string()).unwrap_or_default(),
            m.status.map(|c| format!("{c:04X}")).unwrap_or_default(),
        ];
        fields.extend(
            tags.iter()
                .map(|t| values.get(t).cloned().unwrap_or_default()),
        );
        csv_row(&mut out, &fields);
    }
    out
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

/// A plain-text report of one association — negotiation, parameters, every
/// operation with its decoded status — for pasting into a ticket. User
/// identity values are never included.
pub fn association_report(store: &TraceStore, conn: ConnectionId) -> String {
    let Some(c) = store.connection(conn) else {
        return String::new();
    };
    let a = c.association();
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
        if let EventKind::Dimse(m) = &ev.kind {
            // A response is identified by the request it answers, even
            // when it also carries a Message ID of its own.
            match (m.op.is_response(), m.message_id, m.responds_to) {
                (true, _, Some(id)) | (false, None, Some(id)) => line += &format!(" re={id}"),
                (_, Some(id), _) => line += &format!(" id={id}"),
                _ => {}
            }
            if let Some(code) = m.status {
                line += &format!("  {}", describe_status(m.op, code).text);
            }
            if let Some(class) = m.command.sop_class() {
                line += &format!("  {}", uid_name(class).unwrap_or(class));
            }
        }
        let details = ev.kind.details();
        if !details.is_empty() {
            line += &format!("  {details}");
        }
        if let Some(t) = store
            .transaction_of(ev.id)
            .filter(|t| t.responses.last() == Some(&ev.id) && t.final_status.is_some())
            && let Some(rtt) = t.rtt
        {
            line += &format!("  (rtt {:.1} ms)", rtt.as_secs_f64() * 1e3);
        }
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

/// A C-STORE instance of the capture.
#[derive(Debug, Clone)]
pub struct CapturedInstance {
    pub event: EventId,
    pub dataset: DatasetRef,
    pub sop_class: Option<String>,
    pub sop_instance: Option<String>,
}

/// Every captured C-STORE instance of the given associations (all when
/// `None`).
pub fn captured_instances(
    store: &TraceStore,
    scope: Option<&[ConnectionId]>,
) -> Vec<CapturedInstance> {
    store
        .events()
        .iter()
        .filter(|ev| scope.is_none_or(|s| s.contains(&ev.connection)))
        .filter_map(|ev| match &ev.kind {
            EventKind::Dimse(m) if m.op == DimseOp::CStoreRq => Some(CapturedInstance {
                event: ev.id,
                dataset: m.dataset.clone()?,
                sop_class: m.command.affected_sop_class.clone(),
                sop_instance: m.command.affected_sop_instance.clone(),
            }),
            _ => None,
        })
        .collect()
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
