//! plan-65 §9 scenarios on synthetic captures.

mod common;

use std::io::Cursor;
use std::time::{Duration, UNIX_EPOCH};

use common::*;
use dicom_core::{Tag, VR};
use dicom_trace::describe::describe_reject;
use dicom_trace::{
    AssociationState, Budget, CloseReason, DatasetStorage, DimseOp, Direction, EventKind,
    Operation, PcapFileSource, TraceConfig, TraceSession, TraceStore, decode_all,
};
use dicom_ul::pdu::PresentationContextResultReason::{
    AbstractSyntaxNotSupported, Acceptance, TransferSyntaxesNotSupported,
};

fn labels(store: &TraceStore, conn: usize) -> Vec<String> {
    let id = store.connections()[conn].meta.id;
    store.events_of(id).map(|e| e.kind.label()).collect()
}

fn dimse(store: &TraceStore) -> Vec<&dicom_trace::DimseMessage> {
    store
        .events()
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Dimse(m) => Some(m.as_ref()),
            _ => None,
        })
        .collect()
}

fn associate(cap: &mut Capture, c: &mut Conn, contexts: &[(u8, &str, &[&str])], ts: &str) {
    c.send(cap, true, &assoc_rq("SCU", "SCP", contexts));
    let results: Vec<_> = contexts
        .iter()
        .map(|(id, _, _)| (*id, Acceptance, ts))
        .collect();
    c.send(cap, false, &assoc_ac("SCU", "SCP", &results));
}

fn release(cap: &mut Capture, c: &mut Conn) {
    c.send(cap, true, &release_rq());
    c.send(cap, false, &release_rp());
    c.fin(cap);
}

fn echo_capture(link: Link) -> Capture {
    let mut cap = Capture::new();
    cap.link = link;
    // Not a DICOM port: detection is by content.
    let mut c = Conn::new(50_000, 5678);
    c.handshake(&mut cap);
    associate(
        &mut cap,
        &mut c,
        &[(1, VERIFICATION, &[IMPLICIT])],
        IMPLICIT,
    );
    c.send(&mut cap, true, &pdata(1, &echo_rq(7), None, 16_384));
    cap.advance(20);
    c.send(&mut cap, false, &pdata(1, &echo_rsp(7, 0), None, 16_384));
    release(&mut cap, &mut c);
    cap
}

fn assert_echo(store: &TraceStore) {
    assert_eq!(store.connections().len(), 1);
    assert_eq!(
        labels(store, 0),
        [
            "A-ASSOCIATE-RQ",
            "A-ASSOCIATE-AC",
            "C-ECHO-RQ",
            "C-ECHO-RSP",
            "A-RELEASE-RQ",
            "A-RELEASE-RP"
        ]
    );
    let tx = &store.transactions()[0];
    assert_eq!(tx.op, Operation::Dimse(DimseOp::CEchoRq));
    assert_eq!(tx.message_id, 7);
    assert_eq!(tx.final_status, Some(0));
    assert!(tx.rtt.unwrap() >= Duration::from_millis(20));
}

#[test]
fn echo() {
    let store = echo_capture(Link::Ethernet).decode();
    assert_echo(&store);
    let conn = &store.connections()[0];
    assert_eq!(conn.meta.client.port(), 50_000);
    assert!(!conn.meta.roles_guessed && !conn.meta.joined_mid_stream);
    assert_eq!(conn.meta.closed.map(|c| c.1), Some(CloseReason::Fin));
    let a = conn.association().unwrap();
    assert_eq!(a.state, AssociationState::Released);
    assert_eq!(a.calling_ae.as_deref(), Some("SCU"));
    assert_eq!(a.contexts[0].abstract_syntax, VERIFICATION);
    assert_eq!(a.contexts[0].accepted_ts.as_deref(), Some(IMPLICIT));
    let EventKind::AssociateRq(rq) = &store.events()[0].kind else {
        panic!()
    };
    assert_eq!(rq.user.max_pdu_length, Some(16_384));
    assert_eq!(
        rq.user.implementation_version_name.as_deref(),
        Some("TESTSCU")
    );
    assert!(rq.lenient_note.is_none());
    assert_eq!(store.events()[2].direction, Direction::ClientToServer);
    assert_eq!(store.events()[3].direction, Direction::ServerToClient);
    assert_eq!(store.pipeline_stats().dimse_streams, 1);
}

#[test]
fn link_types_and_file_formats() {
    for link in [Link::Null, Link::RawIp, Link::Sll2] {
        assert_echo(&echo_capture(link).decode());
    }
    let cap = echo_capture(Link::Ethernet);
    for bytes in [cap.pcap(), cap.pcapng(true), cap.pcapng(false)] {
        let mut src = PcapFileSource::from_reader(Cursor::new(bytes)).unwrap();
        let mut store = TraceStore::new(Budget::default());
        store.ingest(decode_all(&mut src, TraceConfig::default()).unwrap());
        assert_echo(&store);
        // Timestamps survive every format and resolution.
        let first = store.events()[0].ts.duration_since(UNIX_EPOCH).unwrap();
        assert_eq!(first.as_secs(), 1_700_000_000);
    }
}

#[test]
fn threaded_session_delivers_everything() {
    let cap = echo_capture(Link::Ethernet);
    let src = PcapFileSource::from_reader(Cursor::new(cap.pcapng(false))).unwrap();
    let (mut handle, rx) = TraceSession::start(Box::new(src), TraceConfig::default()).unwrap();
    let mut store = TraceStore::new(Budget::default());
    for batch in rx.iter() {
        let done = batch.finished;
        store.ingest(batch);
        if done {
            break;
        }
    }
    handle.stop();
    assert!(store.finished());
    assert_echo(&store);
}

fn find_capture() -> Capture {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_001, 104);
    c.handshake(&mut cap);
    associate(
        &mut cap,
        &mut c,
        &[(1, STUDY_ROOT_FIND, &[EXPLICIT])],
        EXPLICIT,
    );
    let ident = encode(
        &dataset(&[
            (Tag(0x0008, 0x0052), VR::CS, "STUDY"),
            (Tag(0x0010, 0x0020), VR::LO, "*"),
        ]),
        EXPLICIT,
    );
    let rq = Cmd::new(0x0020)
        .ui(AFFECTED_CLASS, STUDY_ROOT_FIND)
        .us(MSG_ID, 3)
        .with_dataset();
    c.send(&mut cap, true, &pdata(1, &rq.bytes(), Some(&ident), 16_384));
    for i in 0..3 {
        let m = encode(
            &dataset(&[(Tag(0x0010, 0x0020), VR::LO, &format!("PAT{i}"))]),
            EXPLICIT,
        );
        let rsp = Cmd::new(0x8020)
            .us(RESPONDS_TO, 3)
            .us(STATUS, 0xFF00)
            .with_dataset();
        c.send(&mut cap, false, &pdata(1, &rsp.bytes(), Some(&m), 16_384));
    }
    c.send(
        &mut cap,
        false,
        &pdata(
            1,
            &Cmd::new(0x8020).us(RESPONDS_TO, 3).us(STATUS, 0).bytes(),
            None,
            16_384,
        ),
    );
    release(&mut cap, &mut c);
    cap
}

#[test]
fn find_with_pending_responses() {
    let store = find_capture().decode();
    assert_eq!(store.transactions().len(), 1);
    let tx = &store.transactions()[0];
    assert_eq!(tx.responses.len(), 4);
    assert_eq!(tx.final_status, Some(0));
    let msgs = dimse(&store);
    let ds = msgs[1].dataset.as_ref().unwrap();
    assert!(ds.parse_error.is_none());
    assert!(!msgs[1].ts_guessed);
    assert!(
        ds.summary
            .contains(&(Tag(0x0010, 0x0020), "PAT0".to_string()))
    );
    assert_eq!(
        store.transaction_of(store.events()[4].id).map(|t| t.id),
        Some(tx.id)
    );
}

fn ct_instance(uid: &str, pixel_bytes: usize) -> Vec<u8> {
    let mut obj = dataset(&[
        (Tag(0x0008, 0x0016), VR::UI, CT_STORAGE),
        (Tag(0x0008, 0x0018), VR::UI, uid),
        (Tag(0x0008, 0x0060), VR::CS, "CT"),
        (Tag(0x0010, 0x0020), VR::LO, "PID1"),
    ]);
    // Multiples of 3 below 0x13: no byte pair in here looks like a PDU header.
    let pixels: Vec<u8> = (0..pixel_bytes).map(|i| (i % 7) as u8 * 3).collect();
    obj.put(dicom_core::DataElement::new(
        Tag(0x7FE0, 0x0010),
        VR::OB,
        dicom_core::PrimitiveValue::from(pixels),
    ));
    encode(&obj, EXPLICIT)
}

fn store_rq(id: u16, uid: &str) -> Vec<u8> {
    Cmd::new(0x0001)
        .ui(AFFECTED_CLASS, CT_STORAGE)
        .ui(AFFECTED_INSTANCE, uid)
        .us(MSG_ID, id)
        .us(0x0700, 0)
        .with_dataset()
        .bytes()
}

fn store_rsp(id: u16, uid: &str, status: u16) -> Vec<u8> {
    Cmd::new(0x8001)
        .ui(AFFECTED_CLASS, CT_STORAGE)
        .ui(AFFECTED_INSTANCE, uid)
        .us(RESPONDS_TO, id)
        .us(STATUS, status)
        .bytes()
}

#[test]
fn store_split_across_pdvs_and_pdus_is_spilled() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_002, 104);
    c.handshake(&mut cap);
    associate(&mut cap, &mut c, &[(1, CT_STORAGE, &[EXPLICIT])], EXPLICIT);
    let instance = ct_instance("1.2.3.100", 100_000);
    c.send(
        &mut cap,
        true,
        &pdata(1, &store_rq(1, "1.2.3.100"), Some(&instance), 4_000),
    );
    c.send(
        &mut cap,
        false,
        &pdata(1, &store_rsp(1, "1.2.3.100", 0), None, 16_384),
    );
    release(&mut cap, &mut c);

    // In memory without a spill directory.
    let store = cap.decode();
    let m = dimse(&store)[0];
    let ds = m.dataset.as_ref().unwrap();
    assert_eq!(ds.len, instance.len() as u64);
    assert!(ds.parse_error.is_none(), "{:?}", ds.parse_error);
    assert!(
        matches!(&ds.storage, DatasetStorage::InMemory(b) if b.as_ref() == instance.as_slice())
    );
    let sop = |obj: &dicom_object::InMemDicomObject| {
        obj.element(Tag(0x0008, 0x0018))
            .unwrap()
            .to_str()
            .unwrap()
            .trim_end_matches('\0')
            .to_owned()
    };
    assert_eq!(sop(&ds.load().unwrap()), "1.2.3.100");
    // With a file meta built from the negotiation, for pixel decoding.
    let file = ds.load_file(Some(CT_STORAGE), Some("1.2.3.100")).unwrap();
    assert_eq!(
        file.meta().transfer_syntax().trim_end_matches('\0'),
        EXPLICIT
    );
    assert_eq!(
        file.meta()
            .media_storage_sop_instance_uid()
            .trim_end_matches('\0'),
        "1.2.3.100"
    );
    let cmd = m.command_object().unwrap();
    assert_eq!(
        cmd.element(Tag(0, 0x0100))
            .unwrap()
            .to_int::<u16>()
            .unwrap(),
        0x0001
    );

    // Spilled as a readable Part-10 file with one.
    let dir = tempfile::tempdir().unwrap();
    let cfg = TraceConfig {
        spill_dir: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let store = cap.decode_with(cfg);
    let m = dimse(&store)[0];
    let DatasetStorage::Spilled(path) = &m.dataset.as_ref().unwrap().storage else {
        panic!("not spilled")
    };
    let file = dicom_object::open_file(path).unwrap();
    assert_eq!(
        file.meta()
            .media_storage_sop_instance_uid()
            .trim_end_matches('\0'),
        "1.2.3.100"
    );
    assert_eq!(
        file.meta().transfer_syntax().trim_end_matches('\0'),
        EXPLICIT
    );
    let pixels = file
        .element(Tag(0x7FE0, 0x0010))
        .unwrap()
        .to_bytes()
        .unwrap();
    assert_eq!(pixels.len(), 100_000);
    assert_eq!(
        sop(&m.dataset.as_ref().unwrap().load().unwrap()),
        "1.2.3.100"
    );
    assert_eq!(store.stats().spilled_bytes, instance.len() as u64);
}

/// A C-MOVE whose SCP opens a store sub-association towards DEST; with
/// `originator`, the C-STORE-RQ names the C-MOVE (0000,1030/1031).
fn move_capture(originator: bool) -> Capture {
    let mut cap = Capture::new();
    let mut a = Conn::new(50_003, 104);
    a.handshake(&mut cap);
    associate(
        &mut cap,
        &mut a,
        &[(1, STUDY_ROOT_MOVE, &[IMPLICIT])],
        IMPLICIT,
    );
    let ident = encode(
        &dataset(&[
            (Tag(0x0008, 0x0052), VR::CS, "STUDY"),
            (Tag(0x0020, 0x000D), VR::UI, "1.2.3"),
        ]),
        IMPLICIT,
    );
    let rq = Cmd::new(0x0021)
        .ui(AFFECTED_CLASS, STUDY_ROOT_MOVE)
        .us(MSG_ID, 9)
        .lo(0x0600, "DEST")
        .with_dataset();
    a.send(&mut cap, true, &pdata(1, &rq.bytes(), Some(&ident), 16_384));

    // The SCP opens the store sub-association towards DEST.
    let mut b = Conn::new(50_100, 11_113);
    b.client.0 = [10, 0, 0, 2];
    b.server.0 = [10, 0, 0, 3];
    b.handshake(&mut cap);
    b.send(
        &mut cap,
        true,
        &assoc_rq("SCP", "DEST", &[(1, CT_STORAGE, &[EXPLICIT])]),
    );
    b.send(
        &mut cap,
        false,
        &assoc_ac("SCP", "DEST", &[(1, Acceptance, EXPLICIT)]),
    );
    let mut sub = Cmd::new(0x0001)
        .ui(AFFECTED_CLASS, CT_STORAGE)
        .ui(AFFECTED_INSTANCE, "1.2.3.1")
        .us(MSG_ID, 1)
        .with_dataset();
    if originator {
        sub = sub.lo(0x1030, "SCU").us(0x1031, 9);
    }
    b.send(
        &mut cap,
        true,
        &pdata(1, &sub.bytes(), Some(&ct_instance("1.2.3.1", 64)), 16_384),
    );
    b.send(
        &mut cap,
        false,
        &pdata(1, &store_rsp(1, "1.2.3.1", 0), None, 16_384),
    );
    release(&mut cap, &mut b);

    let pending = Cmd::new(0x8021)
        .us(RESPONDS_TO, 9)
        .us(STATUS, 0xFF00)
        .us(0x1020, 1)
        .us(0x1021, 1)
        .us(0x1022, 0)
        .us(0x1023, 0);
    a.send(&mut cap, false, &pdata(1, &pending.bytes(), None, 16_384));
    let failed = encode(
        &dataset(&[(Tag(0x0008, 0x0058), VR::UI, "1.2.3.2")]),
        IMPLICIT,
    );
    let fin = Cmd::new(0x8021)
        .us(RESPONDS_TO, 9)
        .us(STATUS, 0xB000)
        .us(0x1021, 1)
        .us(0x1022, 1)
        .us(0x1023, 0)
        .with_dataset();
    a.send(
        &mut cap,
        false,
        &pdata(1, &fin.bytes(), Some(&failed), 16_384),
    );
    release(&mut cap, &mut a);
    cap
}

#[test]
fn move_with_sub_association() {
    let store = move_capture(true).decode();
    assert_eq!(store.connections().len(), 2);
    assert_eq!(
        store.connections()[1]
            .association()
            .unwrap()
            .called_ae
            .as_deref(),
        Some("DEST")
    );
    let msgs = dimse(&store);
    let rq = msgs.iter().find(|m| m.op == DimseOp::CMoveRq).unwrap();
    assert_eq!(rq.command.move_destination.as_deref(), Some("DEST"));
    let sub = msgs.iter().find(|m| m.op == DimseOp::CStoreRq).unwrap();
    assert_eq!(sub.command.move_originator_ae.as_deref(), Some("SCU"));
    assert_eq!(sub.command.move_originator_message_id, Some(9));
    let last = msgs.iter().rfind(|m| m.op == DimseOp::CMoveRsp).unwrap();
    assert_eq!(
        (last.command.completed, last.command.failed),
        (Some(1), Some(1))
    );
    let failed_list = &last.dataset.as_ref().unwrap().summary;
    assert!(failed_list.contains(&(Tag(0x0008, 0x0058), "1.2.3.2".to_string())));
    let tx = store
        .transactions()
        .iter()
        .find(|t| t.op == Operation::Dimse(DimseOp::CMoveRq))
        .unwrap();
    assert_eq!((tx.responses.len(), tx.final_status), (2, Some(0xB000)));
    assert_eq!(store.stats().warnings, 1);

    // The sub-association is linked to the C-MOVE, confirmed by the
    // Move Originator fields.
    let (a, b) = (
        store.connections()[0].meta.id,
        store.connections()[1].meta.id,
    );
    assert_eq!(tx.sub_associations, [b]);
    let (parent, confirmed) = store.move_parent(b).unwrap();
    assert_eq!((parent.id, confirmed), (tx.id, true));
    assert!(store.move_parent(a).is_none());
    assert_eq!(store.with_sub_associations(a), [a, b]);
}

#[test]
fn move_sub_association_inferred_from_destination() {
    let store = move_capture(false).decode();
    let b = store.connections()[1].meta.id;
    let (parent, confirmed) = store.move_parent(b).unwrap();
    assert_eq!(
        (parent.op, confirmed),
        (Operation::Dimse(DimseOp::CMoveRq), false)
    );
}

#[test]
fn move_link_confirmed_against_the_right_c_move() {
    // Two C-MOVEs to DEST pending on different associations; the store
    // sub-association names message 9 from SCU2.
    let mut cap = Capture::new();
    let mut conns = Vec::new();
    for (port, calling, id) in [(50_010, "SCU1", 9u16), (50_011, "SCU2", 9)] {
        let mut c = Conn::new(port, 104);
        c.handshake(&mut cap);
        c.send(
            &mut cap,
            true,
            &assoc_rq(calling, "SCP", &[(1, STUDY_ROOT_MOVE, &[IMPLICIT])]),
        );
        c.send(
            &mut cap,
            false,
            &assoc_ac(calling, "SCP", &[(1, Acceptance, IMPLICIT)]),
        );
        let rq = Cmd::new(0x0021)
            .ui(AFFECTED_CLASS, STUDY_ROOT_MOVE)
            .us(MSG_ID, id)
            .lo(0x0600, "DEST")
            .with_dataset();
        let ident = encode(
            &dataset(&[(Tag(0x0008, 0x0052), VR::CS, "STUDY")]),
            IMPLICIT,
        );
        c.send(&mut cap, true, &pdata(1, &rq.bytes(), Some(&ident), 16_384));
        conns.push(c);
    }
    let mut b = Conn::new(50_100, 11_113);
    b.client.0 = [10, 0, 0, 2];
    b.server.0 = [10, 0, 0, 3];
    b.handshake(&mut cap);
    b.send(
        &mut cap,
        true,
        &assoc_rq("SCP", "DEST", &[(1, CT_STORAGE, &[EXPLICIT])]),
    );
    b.send(
        &mut cap,
        false,
        &assoc_ac("SCP", "DEST", &[(1, Acceptance, EXPLICIT)]),
    );
    let sub = Cmd::new(0x0001)
        .ui(AFFECTED_CLASS, CT_STORAGE)
        .ui(AFFECTED_INSTANCE, "1.2.3.1")
        .us(MSG_ID, 1)
        .lo(0x1030, "SCU2")
        .us(0x1031, 9)
        .with_dataset();
    b.send(
        &mut cap,
        true,
        &pdata(1, &sub.bytes(), Some(&ct_instance("1.2.3.1", 64)), 16_384),
    );
    let store = cap.decode();
    let sub_conn = store
        .connections()
        .iter()
        .find(|c| c.association().unwrap().called_ae.as_deref() == Some("DEST"))
        .unwrap()
        .meta
        .id;
    let (parent, confirmed) = store.move_parent(sub_conn).unwrap();
    assert!(confirmed);
    let parent_conn = store.connection(parent.connection).unwrap();
    assert_eq!(
        parent_conn.association().unwrap().calling_ae.as_deref(),
        Some("SCU2")
    );
    // Only the confirmed parent lists it.
    let listing: Vec<_> = store
        .transactions()
        .iter()
        .filter(|t| t.sub_associations.contains(&sub_conn))
        .collect();
    assert_eq!(listing.len(), 1);
}

#[test]
fn pcapng_export_of_selected_associations() {
    use dicom_trace::export::{PacketSelector, export_pcapng};
    let cap = move_capture(true);
    let store = cap.decode();
    let (a, b) = (
        store.connections()[0].meta.id,
        store.connections()[1].meta.id,
    );
    let reread = || PcapFileSource::from_reader(Cursor::new(cap.pcapng(false))).unwrap();

    // Only the sub-association.
    let mut out = Vec::new();
    let n = export_pcapng(&mut reread(), &mut out, &PacketSelector::new(&store, &[b])).unwrap();
    assert_eq!(n.read, cap.frames.len() as u64);
    assert!(n.written > 0 && n.written < n.read);
    let mut src = PcapFileSource::from_reader(Cursor::new(out)).unwrap();
    let mut only_b = TraceStore::new(Budget::default());
    only_b.ingest(decode_all(&mut src, TraceConfig::default()).unwrap());
    assert_eq!(only_b.connections().len(), 1);
    assert_eq!(
        only_b.connections()[0]
            .association()
            .unwrap()
            .called_ae
            .as_deref(),
        Some("DEST")
    );
    assert_eq!(labels(&only_b, 0), labels(&store, 1));

    // Both: every frame of the capture belongs to one of them.
    let mut out = Vec::new();
    let n = export_pcapng(
        &mut reread(),
        &mut out,
        &PacketSelector::new(&store, &[a, b]),
    )
    .unwrap();
    assert_eq!(n.written, n.read);
}

#[test]
fn pcapng_export_splits_port_reuse() {
    use dicom_trace::export::{PacketSelector, export_pcapng};
    let mut cap = Capture::new();
    for _ in 0..2 {
        let mut c = Conn::new(50_020, 104);
        c.handshake(&mut cap);
        associate(
            &mut cap,
            &mut c,
            &[(1, VERIFICATION, &[IMPLICIT])],
            IMPLICIT,
        );
        release(&mut cap, &mut c);
        cap.advance(1_000);
    }
    let store = cap.decode();
    assert_eq!(store.connections().len(), 2);
    let second = store.connections()[1].meta.id;
    let mut out = Vec::new();
    let mut src = PcapFileSource::from_reader(Cursor::new(cap.pcapng(false))).unwrap();
    let n = export_pcapng(&mut src, &mut out, &PacketSelector::new(&store, &[second])).unwrap();
    assert_eq!(n.written * 2, n.read);
}

#[test]
fn recording_source_records_what_it_passes_on() {
    let cap = echo_capture(Link::Ethernet);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("raw.pcapng");
    let inner = PcapFileSource::from_reader(Cursor::new(cap.pcapng(false))).unwrap();
    let mut rec = dicom_trace::RecordingSource::new(Box::new(inner), &path);
    let batch = decode_all(&mut rec, TraceConfig::default()).unwrap();
    assert!(batch.stats.recorded_bytes > 0);
    drop(rec);
    let mut store = TraceStore::new(Budget::default());
    store.ingest(batch);
    assert_echo(&store);

    let mut again = PcapFileSource::open(&path).unwrap();
    let mut store = TraceStore::new(Budget::default());
    store.ingest(decode_all(&mut again, TraceConfig::default()).unwrap());
    assert_echo(&store);
}

#[test]
fn csv_exports_and_report() {
    use dicom_trace::export::{Scope, connection_report, events_csv, query_results_csv};
    let store = find_capture().decode();
    let ids: Vec<_> = store.events().iter().map(|e| e.id).collect();
    let csv = events_csv(&store, &ids);
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), ids.len() + 1);
    assert!(lines[0].starts_with("event,time_utc,"));
    assert!(csv.contains("C-FIND-RQ"));
    assert!(csv.contains("Pending (FF00H)"));

    let find = query_results_csv(&store, Scope::All);
    let lines: Vec<&str> = find.lines().collect();
    // Header and three matches; the final response has no dataset.
    assert_eq!(lines.len(), 4, "{find}");
    assert!(lines[0].contains("PatientID (0010,0020)"));
    assert!(lines[1].ends_with(",PAT0"));
    assert!(lines[3].ends_with(",PAT2"));

    let conn = store.connections()[0].meta.id;
    let report = connection_report(&store, conn);
    assert!(report.contains("DICOM association #1: SCU -> SCP"));
    assert!(report.contains("Study Root Query/Retrieve Information Model - FIND"));
    assert!(report.contains("result: accepted"));
    assert!(report.contains("Outcome:  released"));
    assert!(report.contains("C-FIND-RSP"));
    assert!(report.contains("Summary: 1 requests, 0 failed"));
}

#[test]
fn statistics_per_operation_and_status() {
    let store = move_capture(true).decode();
    let s = dicom_trace::stats::statistics(&store);
    assert_eq!(s.associations.len(), 2);
    assert!(s.associations.iter().all(|a| a.throughput.is_some()));
    let mv = s
        .ops
        .iter()
        .find(|o| o.op == Operation::Dimse(DimseOp::CMoveRq))
        .unwrap();
    assert_eq!((mv.requests, mv.answered, mv.warnings), (1, 1, 1));
    assert!(mv.rtt_min.is_some() && mv.rtt_min == mv.rtt_max);
    let st = s
        .ops
        .iter()
        .find(|o| o.op == Operation::Dimse(DimseOp::CStoreRq))
        .unwrap();
    assert!(st.request_bytes > 64);
    let codes: Vec<(Operation, u16, usize)> =
        s.statuses.iter().map(|c| (c.op, c.code, c.count)).collect();
    assert!(codes.contains(&(Operation::Dimse(DimseOp::CMoveRq), 0xB000, 1)));
    assert!(codes.contains(&(Operation::Dimse(DimseOp::CStoreRq), 0x0000, 1)));
}

#[test]
fn instances_saved_to_a_folder() {
    use dicom_trace::export::{Scope, captured_instances, save_instances};
    let cap = move_capture(true);
    let out = tempfile::tempdir().unwrap();
    // In memory (no spill directory) and spilled.
    let spill = tempfile::tempdir().unwrap();
    for cfg in [
        TraceConfig::default(),
        TraceConfig {
            spill_dir: Some(spill.path().to_path_buf()),
            ..Default::default()
        },
    ] {
        let store = cap.decode_with(cfg);
        let a = store.connections()[0].meta.id;
        assert!(captured_instances(&store, Scope::Connections(&[a])).is_empty());
        let scope = store.with_sub_associations(a);
        let instances = captured_instances(&store, Scope::Connections(&scope));
        assert_eq!(instances.len(), 1);
        let report = save_instances(&instances, out.path());
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        let file = dicom_object::open_file(&report.saved[0]).unwrap();
        assert_eq!(
            file.meta()
                .media_storage_sop_instance_uid()
                .trim_end_matches('\0'),
            "1.2.3.1"
        );
    }
    // The second save did not overwrite the first.
    let mut names: Vec<_> = std::fs::read_dir(out.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["1.2.3.1-2.dcm", "1.2.3.1.dcm"]);
}

#[test]
fn known_peers_tag_acceptors() {
    use dicom_trace::KnownPeer;
    use dicom_trace::peers::peer_name;
    let store = move_capture(true).decode();
    let peer = |name: &str, ae: &str, host: &str, port: u16| KnownPeer {
        name: name.into(),
        protocol: dicom_trace::Protocol::Dimse,
        ae_title: ae.into(),
        host: host.into(),
        port,
    };
    let peers = [
        peer("wrong port", "SCP", "", 105),
        peer("wrong host", "SCP", "10.9.9.9", 104),
        peer("Archive", "SCP", "10.0.0.2", 104),
        peer("Workstation", "DEST", "ws.example.org", 11_113),
    ];
    let names: Vec<_> = store
        .connections()
        .iter()
        .map(|c| peer_name(&peers, c))
        .collect();
    assert_eq!(names, [Some("Archive"), Some("Workstation")]);
}

#[test]
fn storage_commitment_n_action_and_n_event_report() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_004, 104);
    c.handshake(&mut cap);
    associate(
        &mut cap,
        &mut c,
        &[(1, STORAGE_COMMITMENT, &[IMPLICIT])],
        IMPLICIT,
    );
    let req = encode(
        &dataset(&[(Tag(0x0008, 0x1195), VR::UI, "1.2.3.99")]),
        IMPLICIT,
    );
    let action = Cmd::new(0x0130)
        .ui(REQUESTED_CLASS, STORAGE_COMMITMENT)
        .ui(REQUESTED_INSTANCE, STORAGE_COMMITMENT_INSTANCE)
        .us(MSG_ID, 1)
        .us(0x1008, 1)
        .with_dataset();
    c.send(
        &mut cap,
        true,
        &pdata(1, &action.bytes(), Some(&req), 16_384),
    );
    let action_rsp = Cmd::new(0x8130)
        .us(RESPONDS_TO, 1)
        .us(STATUS, 0)
        .us(0x1008, 1);
    c.send(
        &mut cap,
        false,
        &pdata(1, &action_rsp.bytes(), None, 16_384),
    );
    // The SCP reports on the same association with its own message ID 1.
    let report = Cmd::new(0x0100)
        .ui(AFFECTED_CLASS, STORAGE_COMMITMENT)
        .ui(AFFECTED_INSTANCE, STORAGE_COMMITMENT_INSTANCE)
        .us(MSG_ID, 1)
        .us(0x1002, 1)
        .with_dataset();
    c.send(
        &mut cap,
        false,
        &pdata(1, &report.bytes(), Some(&req), 16_384),
    );
    c.send(
        &mut cap,
        true,
        &pdata(
            1,
            &Cmd::new(0x8100).us(RESPONDS_TO, 1).us(STATUS, 0).bytes(),
            None,
            16_384,
        ),
    );
    release(&mut cap, &mut c);

    let store = cap.decode();
    let txs = store.transactions();
    assert_eq!(txs.len(), 2);
    assert_eq!(
        (txs[0].op, txs[0].final_status),
        (Operation::Dimse(DimseOp::NActionRq), Some(0))
    );
    assert_eq!(
        (txs[1].op, txs[1].final_status),
        (Operation::Dimse(DimseOp::NEventReportRq), Some(0))
    );
    let msgs = dimse(&store);
    assert_eq!(msgs[0].command.action_type_id, Some(1));
    assert_eq!(
        msgs[0].command.sop_instance(),
        Some(STORAGE_COMMITMENT_INSTANCE)
    );
    assert_eq!(msgs[2].command.event_type_id, Some(1));
}

#[test]
fn rejected_association() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_005, 104);
    c.handshake(&mut cap);
    c.send(
        &mut cap,
        true,
        &assoc_rq("SCU", "WRONG", &[(1, VERIFICATION, &[IMPLICIT])]),
    );
    c.send(&mut cap, false, &[0x03, 0, 0, 0, 0, 4, 0, 1, 1, 7]);
    c.fin(&mut cap);
    let store = cap.decode();
    assert_eq!(
        store.connections()[0].association().unwrap().state,
        AssociationState::Rejected
    );
    let EventKind::AssociateRj {
        result,
        source,
        reason,
    } = store.events()[1].kind
    else {
        panic!()
    };
    assert!(describe_reject(result, source, reason).contains("called AE title not recognized"));
}

#[test]
fn partially_rejected_presentation_contexts() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_006, 104);
    c.handshake(&mut cap);
    let mr = "1.2.840.10008.5.1.4.1.1.4";
    let jpeg = "1.2.840.10008.1.2.4.50";
    c.send(
        &mut cap,
        true,
        &assoc_rq(
            "SCU",
            "SCP",
            &[
                (1, CT_STORAGE, &[EXPLICIT, IMPLICIT]),
                (3, mr, &[jpeg]),
                (5, "1.2.3.4", &[IMPLICIT]),
            ],
        ),
    );
    c.send(
        &mut cap,
        false,
        &assoc_ac(
            "SCU",
            "SCP",
            &[
                (1, Acceptance, EXPLICIT),
                (3, TransferSyntaxesNotSupported, IMPLICIT),
                (5, AbstractSyntaxNotSupported, IMPLICIT),
            ],
        ),
    );
    release(&mut cap, &mut c);
    let store = cap.decode();
    let ctx = &store.connections()[0].association().unwrap().contexts;
    assert_eq!(ctx.len(), 3);
    assert_eq!(
        (
            ctx[0].abstract_syntax.as_str(),
            ctx[0].accepted_ts.as_deref()
        ),
        (CT_STORAGE, Some(EXPLICIT))
    );
    assert_eq!(ctx[0].proposed_ts, [EXPLICIT, IMPLICIT]);
    assert_eq!(
        (
            ctx[1].abstract_syntax.as_str(),
            ctx[1].result,
            ctx[1].accepted_ts.as_deref()
        ),
        (mr, 4, None)
    );
    assert_eq!(
        (ctx[2].abstract_syntax.as_str(), ctx[2].result),
        ("1.2.3.4", 3)
    );
}

#[test]
fn out_of_order_duplicates_and_wraparound() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_007, 104);
    c.cseq = u32::MAX - 3000;
    c.handshake(&mut cap);
    associate(&mut cap, &mut c, &[(1, CT_STORAGE, &[EXPLICIT])], EXPLICIT);
    let instance = ct_instance("1.2.3.7", 20_000);
    let mut frames = c.segments(
        &cap,
        true,
        &pdata(1, &store_rq(1, "1.2.3.7"), Some(&instance), 4_000),
    );
    // Swap neighbours and duplicate every third segment.
    for pair in frames.chunks_mut(2) {
        pair.reverse();
    }
    for (i, f) in frames.into_iter().enumerate() {
        if i % 3 == 0 {
            cap.push_frame(f.clone());
        }
        cap.push_frame(f);
    }
    c.send(
        &mut cap,
        false,
        &pdata(1, &store_rsp(1, "1.2.3.7", 0), None, 16_384),
    );
    release(&mut cap, &mut c);

    let store = cap.decode();
    assert!(
        !store
            .events()
            .iter()
            .any(|e| matches!(e.kind, EventKind::Desync { .. }))
    );
    let ds = dimse(&store)[0].dataset.clone().unwrap();
    assert!(
        matches!(&ds.storage, DatasetStorage::InMemory(b) if b.as_ref() == instance.as_slice())
    );
    assert_eq!(store.transactions()[0].final_status, Some(0));
}

#[test]
fn lost_segment_desyncs_then_next_operation_decodes() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_008, 104);
    c.handshake(&mut cap);
    associate(
        &mut cap,
        &mut c,
        &[(1, CT_STORAGE, &[EXPLICIT]), (3, VERIFICATION, &[IMPLICIT])],
        EXPLICIT,
    );
    let instance = ct_instance("1.2.3.8", 30_000);
    let frames = c.segments(
        &cap,
        true,
        &pdata(1, &store_rq(1, "1.2.3.8"), Some(&instance), 8_000),
    );
    let lost = frames.len() / 2;
    for (i, f) in frames.into_iter().enumerate() {
        if i != lost {
            cap.push_frame(f);
        }
    }
    cap.advance(3_000); // past the gap timeout
    c.send(&mut cap, true, &pdata(3, &echo_rq(2), None, 16_384));
    c.send(&mut cap, false, &pdata(3, &echo_rsp(2, 0), None, 16_384));
    release(&mut cap, &mut c);

    let store = cap.decode();
    let desync = store.events().iter().find_map(|e| match e.kind {
        EventKind::Desync { bytes_missing, .. } => Some(bytes_missing),
        _ => None,
    });
    assert_eq!(desync, Some(1460));
    assert!(store.connections()[0].association().unwrap().desynced);
    let msgs = dimse(&store);
    let st = msgs.iter().find(|m| m.op == DimseOp::CStoreRq).unwrap();
    assert!(st.dataset.is_none() && st.parse_error.as_deref().unwrap().contains("gap"));
    let echo = store
        .transactions()
        .iter()
        .find(|t| t.op == Operation::Dimse(DimseOp::CEchoRq))
        .unwrap();
    assert_eq!(echo.final_status, Some(0));
    assert_eq!(store.pipeline_stats().gaps, 1);
    assert_eq!(
        store.connections()[0].association().unwrap().state,
        AssociationState::Released
    );
}

#[test]
fn mid_stream_join() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_009, 104);
    // No handshake, no association negotiation in the capture.
    let ident = encode(&dataset(&[(Tag(0x0010, 0x0020), VR::LO, "X")]), EXPLICIT);
    let rq = Cmd::new(0x0020)
        .ui(AFFECTED_CLASS, STUDY_ROOT_FIND)
        .us(MSG_ID, 4)
        .with_dataset();
    c.send(&mut cap, true, &pdata(1, &rq.bytes(), Some(&ident), 16_384));
    c.send(
        &mut cap,
        false,
        &pdata(
            1,
            &Cmd::new(0x8020).us(RESPONDS_TO, 4).us(STATUS, 0).bytes(),
            None,
            16_384,
        ),
    );
    c.send(&mut cap, true, &pdata(3, &echo_rq(5), None, 16_384));
    c.send(&mut cap, false, &pdata(3, &echo_rsp(5, 0), None, 16_384));

    let store = cap.decode();
    let conn = &store.connections()[0];
    assert!(conn.meta.joined_mid_stream);
    assert!(!conn.meta.roles_guessed);
    assert_eq!(conn.meta.server.port(), 104);
    assert_eq!(conn.association().unwrap().state, AssociationState::Unknown);
    assert_eq!(store.transactions().len(), 2);
    assert!(
        store
            .transactions()
            .iter()
            .all(|t| t.final_status == Some(0))
    );
    let find = dimse(&store)[0];
    assert!(find.ts_guessed);
    assert_eq!(find.dataset.as_ref().unwrap().transfer_syntax, EXPLICIT);
    assert!(find.dataset.as_ref().unwrap().parse_error.is_none());
}

#[test]
fn port_reuse_after_fin_is_a_new_association() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_010, 104);
    for _ in 0..2 {
        c.handshake(&mut cap);
        associate(
            &mut cap,
            &mut c,
            &[(1, VERIFICATION, &[IMPLICIT])],
            IMPLICIT,
        );
        c.send(&mut cap, true, &pdata(1, &echo_rq(1), None, 16_384));
        c.send(&mut cap, false, &pdata(1, &echo_rsp(1, 0), None, 16_384));
        release(&mut cap, &mut c);
        c.cseq = c.cseq.wrapping_add(100_000);
    }
    let store = cap.decode();
    assert_eq!(store.connections().len(), 2);
    for conn in store.connections() {
        assert_eq!(
            conn.association().unwrap().state,
            AssociationState::Released
        );
        assert_eq!(conn.stats.requests, 1);
    }
}

#[test]
fn responses_pair_by_message_id_being_responded_to() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_011, 104);
    c.handshake(&mut cap);
    associate(
        &mut cap,
        &mut c,
        &[(1, VERIFICATION, &[IMPLICIT])],
        IMPLICIT,
    );
    c.send(&mut cap, true, &pdata(1, &echo_rq(1), None, 16_384));
    c.send(&mut cap, true, &pdata(1, &echo_rq(2), None, 16_384));
    c.send(
        &mut cap,
        false,
        &pdata(1, &echo_rsp(2, 0x0110), None, 16_384),
    );
    c.send(&mut cap, false, &pdata(1, &echo_rsp(1, 0), None, 16_384));
    release(&mut cap, &mut c);
    let store = cap.decode();
    let txs = store.transactions();
    assert_eq!((txs[0].message_id, txs[0].final_status), (1, Some(0)));
    assert_eq!((txs[1].message_id, txs[1].final_status), (2, Some(0x0110)));
    assert_eq!(store.stats().failures, 1);
    assert_eq!(store.connections()[0].stats.failed, 1);
}

#[test]
fn stray_pdata_header_with_huge_length_does_not_stall() {
    // Joined mid-stream onto garbage that starts like a P-DATA-TF header.
    let mut cap = Capture::new();
    let mut c = Conn::new(50_012, 104);
    let mut bytes = vec![0x04, 0x00, 0xFF, 0xFF, 0xFF, 0xF0, 1, 2, 3, 4, 5];
    bytes.extend(pdata(1, &echo_rq(6), None, 16_384));
    c.send(&mut cap, true, &bytes);
    c.send(&mut cap, false, &pdata(1, &echo_rsp(6, 0), None, 16_384));
    let store = cap.decode();
    assert_eq!(store.transactions().len(), 1);
    assert_eq!(store.transactions()[0].final_status, Some(0));

    // Synced: an absurd length is a protocol error, and decoding recovers.
    let mut cap = Capture::new();
    let mut c = Conn::new(50_013, 104);
    c.handshake(&mut cap);
    associate(
        &mut cap,
        &mut c,
        &[(1, VERIFICATION, &[IMPLICIT])],
        IMPLICIT,
    );
    let mut bytes = vec![0x04, 0x00, 0x40, 0x00, 0x00, 0x00];
    bytes.extend(pdata(1, &echo_rq(6), None, 16_384));
    c.send(&mut cap, true, &bytes);
    c.send(&mut cap, false, &pdata(1, &echo_rsp(6, 0), None, 16_384));
    release(&mut cap, &mut c);
    let store = cap.decode();
    assert!(
        store
            .events()
            .iter()
            .any(|e| matches!(e.kind, EventKind::ProtocolError { .. }))
    );
    assert_eq!(store.transactions()[0].final_status, Some(0));
    assert_eq!(
        store.connections()[0].association().unwrap().state,
        AssociationState::Released
    );
}

#[test]
fn tls_and_non_dicom_streams_are_not_dissected() {
    let mut cap = Capture::new();
    let mut tls = Conn::new(50_014, 2762);
    tls.handshake(&mut cap);
    tls.send(
        &mut cap,
        true,
        &[0x16, 0x03, 0x01, 0x00, 0x05, 1, 0, 0, 1, 0],
    );
    tls.fin(&mut cap);
    // First byte 01H but no A-ASSOCIATE-RQ header, on a non-DICOM port (D10).
    let mut other = Conn::new(50_015, 9999);
    other.handshake(&mut cap);
    other.send(&mut cap, true, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    other.fin(&mut cap);
    let store = cap.decode();
    assert!(store.connections().is_empty());
    let s = store.pipeline_stats();
    assert_eq!(
        (s.tls_streams, s.ignored_streams, s.dimse_streams),
        (1, 1, 0)
    );
}

#[test]
fn lenient_fallback_for_pdus_dicom_ul_refuses() {
    let mut rq = assoc_rq("SCU", "SCP", &[(1, VERIFICATION, &[IMPLICIT])]);
    // An unknown variable item: dicom-ul rejects the whole A-ASSOCIATE-RQ.
    rq.extend_from_slice(&[0x99, 0, 0, 2, 0xAB, 0xCD]);
    let len = (rq.len() - 6) as u32;
    rq[2..6].copy_from_slice(&len.to_be_bytes());

    let mut cap = Capture::new();
    let mut c = Conn::new(50_016, 104);
    c.handshake(&mut cap);
    c.send(&mut cap, true, &rq);
    c.send(
        &mut cap,
        false,
        &assoc_ac("SCU", "SCP", &[(1, Acceptance, IMPLICIT)]),
    );
    c.send(&mut cap, true, &pdata(1, &echo_rq(1), None, 16_384));
    c.send(&mut cap, false, &pdata(1, &echo_rsp(1, 0), None, 16_384));
    release(&mut cap, &mut c);

    let store = cap.decode();
    let EventKind::AssociateRq(rq) = &store.events()[0].kind else {
        panic!()
    };
    assert!(rq.lenient_note.is_some());
    assert_eq!(rq.calling_ae, "SCU");
    assert_eq!(rq.contexts.len(), 1);
    assert_eq!(rq.user.max_pdu_length, Some(16_384));
    assert_eq!(
        rq.user.implementation_class_uid.as_deref(),
        Some("1.2.3.4.5")
    );
    assert_eq!(
        store.connections()[0].association().unwrap().contexts[0].abstract_syntax,
        VERIFICATION
    );
    assert_eq!(store.transactions()[0].final_status, Some(0));
}

#[test]
fn budget_stops_visibly() {
    let cap = echo_capture(Link::Ethernet);
    let mut src = PcapFileSource::from_reader(Cursor::new(cap.pcapng(false))).unwrap();
    let batch = decode_all(&mut src, TraceConfig::default()).unwrap();
    let mut store = TraceStore::new(Budget {
        max_events: 3,
        ..Default::default()
    });
    assert!(!store.ingest(batch));
    assert!(store.budget_exceeded());
    assert_eq!(store.events().len(), 3);
    assert_eq!(store.stats().events_over_budget, 3);
}

/// Opt-in: `TRACE_TEST_PCAP=<file>` decodes a real capture. No panics, no
/// parse errors on accepted associations, and HTTP bodies without problems
/// (complete, DICOM JSON and instances parse).
#[test]
fn real_capture_from_env() {
    let Ok(path) = std::env::var("TRACE_TEST_PCAP") else {
        return;
    };
    let mut src = PcapFileSource::open(std::path::Path::new(&path)).unwrap();
    let mut store = TraceStore::new(Budget::default());
    store.ingest(decode_all(&mut src, TraceConfig::default()).unwrap());
    eprintln!(
        "{} connections, {} events, {:?}",
        store.connections().len(),
        store.events().len(),
        store.pipeline_stats()
    );
    for conn in store.connections() {
        if conn.desynced()
            || conn
                .association()
                .is_some_and(|a| a.state == AssociationState::Unknown)
        {
            continue;
        }
        for e in store.events_of(conn.meta.id) {
            let body = match &e.kind {
                EventKind::Dimse(m) => {
                    assert!(m.parse_error.is_none(), "{:?}: {:?}", m.op, m.parse_error);
                    if let Some(ds) = &m.dataset {
                        assert!(ds.parse_error.is_none(), "{:?}: {:?}", m.op, ds.parse_error);
                    }
                    continue;
                }
                EventKind::HttpRequest(r) => &r.body,
                EventKind::HttpResponse(r) => &r.body,
                _ => continue,
            };
            let label = e.kind.label();
            assert!(
                body.problem.is_none(),
                "#{} {label}: {:?}",
                e.id.0,
                body.problem
            );
            for ds in body.instances() {
                assert!(
                    ds.parse_error.is_none(),
                    "#{} {label}: {:?}",
                    e.id.0,
                    ds.parse_error
                );
            }
            if let Some(parsed) = body.content.dicom_json() {
                let n = parsed.unwrap_or_else(|err| panic!("#{} {label}: {err}", e.id.0));
                eprintln!("#{} {label}: {} DICOM JSON datasets", e.id.0, n.len());
            }
        }
    }
}
