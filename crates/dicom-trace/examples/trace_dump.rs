//! Prints the decoded DIMSE traffic of a capture file, or of a live capture.
//!
//! `cargo run -p dicom-trace --example trace_dump -- capture.pcapng [port...]`
//! `cargo run -p dicom-trace --example trace_dump -- --live <interface> <seconds> [bpf filter]`
//! `cargo run -p dicom-trace --example trace_dump -- --list` (live-capture
//! availability and the capture interfaces; opens nothing)

use std::path::Path;
use std::time::{Duration, Instant};

use dicom_trace::describe::{
    describe_abort, describe_reject, describe_status, pc_result_name, uid_name,
};
use dicom_trace::{
    Budget, Direction, EventKind, LiveAvailability, LiveConfig, LiveSource, PcapFileSource,
    TraceConfig, TraceSession, TraceStore, decode_all, live,
};

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let store = match args.first().map(String::as_str) {
        None => {
            eprintln!(
                "usage: trace_dump <capture.pcap[ng]> [extra DICOM port...]\n       \
                 trace_dump --live <interface> <seconds> [bpf filter]\n       \
                 trace_dump --list"
            );
            std::process::exit(2);
        }
        Some("--list") => {
            list();
            return;
        }
        Some("--live") => live_capture(&args[1..]),
        Some(path) => {
            let mut cfg = TraceConfig::default();
            cfg.dicom_ports
                .extend(args[1..].iter().filter_map(|p| p.parse::<u16>().ok()));
            let mut src = PcapFileSource::open(Path::new(path)).unwrap_or_else(|e| fail(e));
            let batch = decode_all(&mut src, cfg).unwrap_or_else(|e| fail(e));
            let mut store = TraceStore::new(Budget::default());
            store.ingest(batch);
            store
        }
    };
    print(&store);
}

/// What the trace tab sees: `probe()` and `interfaces()`. Needs no rights.
fn list() {
    match live::probe() {
        LiveAvailability::Unavailable { reason } => println!("Unavailable: {reason}"),
        LiveAvailability::NeedsRights { version, hint } => {
            println!("NeedsRights ({version}): {hint}");
        }
        LiveAvailability::Available { version, warning } => {
            println!("Available ({version})");
            if let Some(w) = warning {
                println!("warning: {w}");
            }
        }
    }
    match live::interfaces() {
        Ok(list) => {
            println!("{} interfaces:", list.len());
            for i in list {
                let flags = [
                    (i.up, "up"),
                    (i.running, "running"),
                    (i.loopback, "loopback"),
                ]
                .iter()
                .filter(|(on, _)| *on)
                .map(|(_, f)| *f)
                .collect::<Vec<_>>()
                .join(",");
                let addrs: Vec<String> = i.addresses.iter().map(ToString::to_string).collect();
                println!(
                    "  {:<16} [{flags}] {}{}",
                    i.name,
                    addrs.join(" "),
                    i.description
                        .map(|d| format!("  ({d})"))
                        .unwrap_or_default()
                );
            }
        }
        Err(e) => println!("interfaces: {e}"),
    }
}

fn live_capture(args: &[String]) -> TraceStore {
    let (Some(interface), Some(secs)) = (args.first(), args.get(1).and_then(|s| s.parse().ok()))
    else {
        fail("--live needs <interface> <seconds>");
    };
    let cfg = LiveConfig {
        interface: interface.clone(),
        filter: args.get(2).cloned().unwrap_or_default(),
    };
    let (source, warnings) = LiveSource::open(&cfg).unwrap_or_else(|e| fail(e));
    for w in warnings {
        eprintln!("warning: {w}");
    }
    eprintln!("capturing on {interface} for {secs} s…");
    let (mut handle, rx) =
        TraceSession::start(Box::new(source), TraceConfig::default()).unwrap_or_else(|e| fail(e));
    let mut store = TraceStore::new(Budget::default());
    let until = Instant::now() + Duration::from_secs(secs);
    loop {
        if Instant::now() >= until {
            handle.request_stop();
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(batch) => {
                let done = batch.finished;
                store.ingest(batch);
                if done {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    handle.stop();
    store
}

fn print(store: &TraceStore) {
    println!("{:?}", store.pipeline_stats());
    for (g, s) in store.web_studies().iter().enumerate() {
        let conns: Vec<String> = s.connections.iter().map(|c| format!("#{}", c.0)).collect();
        println!(
            "study {}: {} requests, {} failed, connections {}",
            store.web_study_label(g),
            s.requests,
            s.failed,
            conns.join(" ")
        );
    }
    for conn in store.connections() {
        let state = conn
            .association()
            .map(|a| format!("{:?}", a.state))
            .unwrap_or_default();
        println!(
            "\n{}  {state}  {} → {}{}{}",
            conn.label(),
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
        for c in conn
            .association()
            .map(|a| a.contexts.as_slice())
            .unwrap_or_default()
        {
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
                    let mut s = format!(
                        "pc {} id {:?}",
                        m.pc_id,
                        if m.op.is_response() {
                            m.responds_to.or(m.message_id)
                        } else {
                            m.message_id.or(m.responds_to)
                        }
                    );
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
                EventKind::HttpRequest(_) | EventKind::HttpResponse(_) => {
                    let mut s = e.kind.details();
                    if let Some((_, info)) = e.kind.status() {
                        s = format!("{}  {s}", info.text);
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
                _ => String::new(),
            };
            println!("  {:>5} {arrow} {:<20} {detail}", e.id.0, e.kind.label());
        }
    }
}
