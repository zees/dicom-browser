//! Prints the decoded DIMSE traffic of a capture file.
//!
//! `cargo run -p dicom-trace --example trace_dump -- capture.pcapng [port...]`

use std::path::Path;

use dicom_trace::describe::{
    describe_abort, describe_reject, describe_status, pc_result_name, uid_name,
};
use dicom_trace::{
    Budget, Direction, EventKind, PcapFileSource, TraceConfig, TraceStore, decode_all,
};

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: trace_dump <capture.pcap[ng]> [extra DICOM port...]");
        std::process::exit(2);
    };
    let mut cfg = TraceConfig::default();
    cfg.dicom_ports
        .extend(args.filter_map(|p| p.parse::<u16>().ok()));
    let mut src = PcapFileSource::open(Path::new(&path)).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    });
    let batch = decode_all(&mut src, cfg).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    });
    let mut store = TraceStore::new(Budget::default());
    store.ingest(batch);

    println!("{:?}", store.pipeline_stats());
    for conn in store.connections() {
        let a = conn.association();
        println!(
            "\n#{} {} → {}  {:?}  {} → {}{}{}",
            conn.meta.id.0,
            a.calling_ae.as_deref().unwrap_or("?"),
            a.called_ae.as_deref().unwrap_or("?"),
            a.state,
            conn.meta.client,
            conn.meta.server,
            if conn.meta.joined_mid_stream {
                "  (joined mid-stream)"
            } else {
                ""
            },
            conn.meta
                .closed
                .map(|(_, r)| format!("  [{}]", r.describe()))
                .unwrap_or_default(),
        );
        for c in &a.contexts {
            println!(
                "    PC {:>3} {:<40} {}{}",
                c.id,
                uid_name(&c.abstract_syntax).unwrap_or(&c.abstract_syntax),
                pc_result_name(c.result),
                c.accepted_ts
                    .as_deref()
                    .map(|t| format!(" ({})", uid_name(t).unwrap_or(t)))
                    .unwrap_or_default(),
            );
        }
        for e in store.events_of(conn.meta.id) {
            let arrow = match e.direction {
                Direction::ClientToServer => "→",
                Direction::ServerToClient => "←",
            };
            let detail = match &e.kind {
                EventKind::AssociateRq(rq) => format!(
                    "{} contexts, max PDU {:?}, impl {:?} {:?}{}",
                    rq.contexts.len(),
                    rq.user.max_pdu_length,
                    rq.user.implementation_class_uid,
                    rq.user.implementation_version_name,
                    rq.lenient_note
                        .as_deref()
                        .map(|n| format!(" [{n}]"))
                        .unwrap_or_default()
                ),
                EventKind::AssociateAc(ac) => format!("max PDU {:?}", ac.user.max_pdu_length),
                EventKind::AssociateRj {
                    result,
                    source,
                    reason,
                } => describe_reject(*result, *source, *reason),
                EventKind::Abort { source, reason } => describe_abort(*source, *reason),
                EventKind::Dimse(m) => {
                    let mut s = format!("pc {} id {:?}", m.pc_id, m.message_id.or(m.responds_to));
                    if let Some(code) = m.status {
                        s += &format!(" {}", describe_status(m.op, code).text);
                    }
                    if let Some(c) = m.command.sop_class() {
                        s += &format!(" {}", uid_name(c).unwrap_or(c));
                    }
                    if let Some(ds) = &m.dataset {
                        s += &format!(
                            " dataset {} B ({})",
                            ds.len,
                            uid_name(&ds.transfer_syntax).unwrap_or(&ds.transfer_syntax)
                        );
                        if let Some(err) = &ds.parse_error {
                            s += &format!(" PARSE ERROR {err}");
                        }
                    }
                    if let Some(err) = &m.parse_error {
                        s += &format!(" ERROR {err}");
                    }
                    if let Some(rtt) = store
                        .transaction_of(e.id)
                        .filter(|t| t.responses.last() == Some(&e.id))
                        .and_then(|t| t.rtt)
                    {
                        s += &format!(" rtt {:.1} ms", rtt.as_secs_f64() * 1e3);
                    }
                    s
                }
                EventKind::Desync {
                    bytes_missing,
                    bytes_discarded,
                } => {
                    format!("{bytes_missing} bytes missing, {bytes_discarded} discarded")
                }
                EventKind::ProtocolError { message } => message.clone(),
                _ => String::new(),
            };
            println!("  {:>5} {arrow} {:<20} {detail}", e.id.0, e.kind.label());
        }
    }
}
