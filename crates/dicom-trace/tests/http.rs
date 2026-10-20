//! DICOMweb over plain HTTP/1.1 (plan-65 §4.6) on synthetic captures:
//! chunked and gzip bodies, multipart STOW with per-instance outcome,
//! pipelined requests, capture gaps and a mid-stream join.

mod common;

use std::io::Write as _;

use common::*;
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_object::meta::FileMetaTableBuilder;
use dicom_trace::describe::{StatusCategory, describe_http_response};
use dicom_trace::export::{
    Scope, captured_instances, connection_report, query_results_csv, study_report,
};
use dicom_trace::{
    BodyContent, DatasetStorage, EventKind, HttpRequest, HttpResponse, Operation, Protocol,
    QueryLevel, TraceConfig, TraceStore, WadoKind, WebService,
};

const PORT: u16 = 8042;

fn request(method: &str, target: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut v = format!("{method} {target} HTTP/1.1\r\n").into_bytes();
    for (n, val) in headers {
        v.extend(format!("{n}: {val}\r\n").bytes());
    }
    if !body.is_empty() {
        v.extend(format!("Content-Length: {}\r\n", body.len()).bytes());
    }
    v.extend(b"\r\n");
    v.extend(body);
    v
}

/// A response; `Content-Length` is added unless a `Transfer-Encoding` is
/// given.
fn response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut v = format!("HTTP/1.1 {status}\r\n").into_bytes();
    for (n, val) in headers {
        v.extend(format!("{n}: {val}\r\n").bytes());
    }
    if !headers.iter().any(|(n, _)| *n == "Transfer-Encoding") {
        v.extend(format!("Content-Length: {}\r\n", body.len()).bytes());
    }
    v.extend(b"\r\n");
    v.extend(body);
    v
}

fn chunked(body: &[u8], size: usize) -> Vec<u8> {
    let mut v = Vec::new();
    for c in body.chunks(size) {
        v.extend(format!("{:x};ext=1\r\n", c.len()).bytes());
        v.extend(c);
        v.extend(b"\r\n");
    }
    v.extend(b"0\r\nX-Trailer: yes\r\n\r\n");
    v
}

fn qido_json(patients: &[&str]) -> String {
    let items: Vec<String> = patients
        .iter()
        .enumerate()
        .map(|(i, p)| {
            format!(
                r#"{{"00100020":{{"vr":"LO","Value":["{p}"]}},"0020000D":{{"vr":"UI","Value":["1.2.{i}"]}}}}"#
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

/// A CT instance as a Part-10 file, `pixels` bytes of OB data.
fn part10(uid: &str, pixels: usize) -> Vec<u8> {
    let mut o = dataset(&[
        (Tag(0x0008, 0x0016), VR::UI, CT_STORAGE),
        (Tag(0x0008, 0x0018), VR::UI, uid),
        (Tag(0x0010, 0x0020), VR::LO, "PAT9"),
        (Tag(0x0020, 0x000D), VR::UI, "1.2.99"),
    ]);
    o.put(DataElement::new(
        Tag(0x0009, 0x0010),
        VR::LO,
        PrimitiveValue::from("PRIVATE"),
    ));
    o.put(DataElement::new(
        Tag(0x0009, 0x1000),
        VR::OB,
        PrimitiveValue::from(vec![7u8; pixels]),
    ));
    let file = o
        .with_meta(
            FileMetaTableBuilder::new()
                .transfer_syntax(EXPLICIT)
                .media_storage_sop_class_uid(CT_STORAGE)
                .media_storage_sop_instance_uid(uid),
        )
        .unwrap();
    let mut v = Vec::new();
    file.write_all(&mut v).unwrap();
    v
}

fn multipart(boundary: &str, parts: &[&[u8]]) -> Vec<u8> {
    let mut v = Vec::new();
    for p in parts {
        v.extend(format!("--{boundary}\r\nContent-Type: application/dicom\r\n\r\n").bytes());
        v.extend(*p);
        v.extend(b"\r\n");
    }
    v.extend(format!("--{boundary}--\r\n").bytes());
    v
}

fn requests(store: &TraceStore) -> Vec<&HttpRequest> {
    store
        .events()
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::HttpRequest(r) => Some(r.as_ref()),
            _ => None,
        })
        .collect()
}

fn responses(store: &TraceStore) -> Vec<&HttpResponse> {
    store
        .events()
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::HttpResponse(r) => Some(r.as_ref()),
            _ => None,
        })
        .collect()
}

fn protocol_errors(store: &TraceStore) -> Vec<String> {
    store
        .events()
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ProtocolError { message } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn qido_with_chunked_dicom_json() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_100, PORT);
    c.mss = 200;
    c.handshake(&mut cap);
    c.send(
        &mut cap,
        true,
        &request(
            "GET",
            "/dicom-web/studies?PatientID=PAT*",
            &[
                ("Host", "pacs:8042"),
                ("Accept", "application/dicom+json"),
                ("Authorization", "Bearer secret-token"),
            ],
            b"",
        ),
    );
    cap.advance(5);
    let json = qido_json(&["PAT0", "PAT1"]);
    c.send(
        &mut cap,
        false,
        &response(
            "200 OK",
            &[
                ("Content-Type", "application/dicom+json"),
                ("Transfer-Encoding", "chunked"),
            ],
            &chunked(json.as_bytes(), 7),
        ),
    );
    c.fin(&mut cap);

    let store = cap.decode();
    assert_eq!(store.pipeline_stats().http_streams, 1);
    let conn = &store.connections()[0];
    assert_eq!(conn.meta.protocol, Protocol::Http);
    assert!(!conn.meta.roles_guessed);
    assert_eq!(conn.http().unwrap().host.as_deref(), Some("pacs:8042"));
    assert_eq!(conn.label(), "#1 HTTP pacs:8042");
    assert!(protocol_errors(&store).is_empty());

    let req = requests(&store)[0];
    assert_eq!(req.service, WebService::Qido(QueryLevel::Studies));
    assert_eq!(store.events()[0].kind.label(), "GET QIDO-RS studies");
    let resp = responses(&store)[0];
    assert_eq!((resp.seq, resp.status), (Some(0), 200));
    assert!(matches!(
        resp.body.content,
        BodyContent::DicomJson { datasets: 2, .. }
    ));
    assert_eq!(resp.body.len, json.len() as u64);
    assert!(store.events()[1].kind.details().contains("2 matches"));

    let tx = &store.transactions()[0];
    assert_eq!(
        tx.op,
        Operation::Http(WebService::Qido(QueryLevel::Studies))
    );
    assert_eq!(tx.final_status, Some(200));
    assert_eq!(tx.final_category, Some(StatusCategory::Success));
    assert!(tx.rtt.is_some());

    let csv = query_results_csv(&store, Scope::All);
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 3, "{csv}");
    assert!(lines[0].contains("PatientID (0010,0020)"));
    assert!(lines[1].contains("QIDO-RS studies response") && lines[1].contains("PAT0"));
    assert!(lines[2].contains("PAT1"));

    let report = connection_report(&store, conn.meta.id);
    assert!(
        report.contains("GET /dicom-web/studies?PatientID=PAT*"),
        "{report}"
    );
    assert!(report.contains("200 OK"));
    assert!(!report.contains("secret-token"));
}

#[test]
fn gzip_metadata() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_101, 8080);
    c.handshake(&mut cap);
    c.send(
        &mut cap,
        true,
        &request(
            "GET",
            "/rs/studies/1.2/series/1.3/metadata",
            &[("Accept-Encoding", "gzip")],
            b"",
        ),
    );
    let json = qido_json(&["PAT7"]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(json.as_bytes()).unwrap();
    let body = gz.finish().unwrap();
    c.send(
        &mut cap,
        false,
        &response(
            "200 OK",
            &[
                ("Content-Type", "application/dicom+json"),
                ("Content-Encoding", "gzip"),
            ],
            &body,
        ),
    );
    c.fin(&mut cap);

    let store = cap.decode();
    let req = requests(&store)[0];
    assert_eq!(req.service, WebService::Wado(WadoKind::Metadata));
    assert_eq!(req.resource.series.as_deref(), Some("1.3"));
    let resp = responses(&store)[0];
    assert_eq!(resp.body.content_encoding.as_deref(), Some("gzip"));
    assert_eq!(resp.body.wire_len, body.len() as u64);
    assert_eq!(resp.body.len, json.len() as u64);
    let objects = resp.body.content.dicom_json().unwrap().unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(
        objects[0]
            .get(Tag(0x0010, 0x0020))
            .unwrap()
            .to_str()
            .unwrap(),
        "PAT7"
    );
}

#[test]
fn stow_multipart_with_continue_and_partial_failure() {
    let spill = tempfile::tempdir().unwrap();
    let mut cap = Capture::new();
    let mut c = Conn::new(50_102, PORT);
    c.handshake(&mut cap);
    let a = part10("1.2.3.1", 3_000);
    let b = part10("1.2.3.2", 5_000);
    let body = multipart("B0und", &[&a, &b]);
    let head = request(
        "POST",
        "/dicom-web/studies",
        &[
            (
                "Content-Type",
                "multipart/related; type=\"application/dicom\"; boundary=B0und",
            ),
            ("Content-Length", &body.len().to_string()),
            ("Expect", "100-continue"),
        ],
        b"",
    );
    c.send(&mut cap, true, &head);
    c.send(&mut cap, false, b"HTTP/1.1 100 Continue\r\n\r\n");
    c.send(&mut cap, true, &body);
    let stow = r#"{"00081198":{"vr":"SQ","Value":[{"00081150":{"vr":"UI","Value":["1.2.840.10008.5.1.4.1.1.2"]},"00081155":{"vr":"UI","Value":["1.2.3.2"]},"00081197":{"vr":"US","Value":[42752]}}]},"00081199":{"vr":"SQ","Value":[{"00081150":{"vr":"UI","Value":["1.2.840.10008.5.1.4.1.1.2"]},"00081155":{"vr":"UI","Value":["1.2.3.1"]}}]}}"#;
    c.send(
        &mut cap,
        false,
        &response(
            "202 Accepted",
            &[("Content-Type", "application/dicom+json")],
            stow.as_bytes(),
        ),
    );
    c.fin(&mut cap);

    let store = cap.decode_with(TraceConfig {
        spill_dir: Some(spill.path().to_path_buf()),
        ..Default::default()
    });
    assert!(
        protocol_errors(&store).is_empty(),
        "{:?}",
        protocol_errors(&store)
    );
    let req = requests(&store)[0];
    assert_eq!(req.service, WebService::Stow);
    assert_eq!(req.body.problem, None);
    let instances = req.body.instances();
    assert_eq!(instances.len(), 2);
    for (d, uid) in instances.iter().zip(["1.2.3.1", "1.2.3.2"]) {
        let DatasetStorage::Spilled(path) = &d.storage else {
            panic!("not spilled: {:?}", d.storage);
        };
        let file = dicom_object::open_file(path).unwrap();
        assert_eq!(
            file.meta()
                .media_storage_sop_instance_uid()
                .trim_end_matches('\0'),
            uid
        );
        assert_eq!(d.transfer_syntax, EXPLICIT);
        assert!(d.summary.iter().any(|(_, v)| v == "PAT9"));
    }

    // The 100 Continue arrived before the request completed; it still
    // pairs.
    let tx = &store.transactions()[0];
    assert_eq!(tx.responses.len(), 2);
    assert_eq!(tx.final_status, Some(202));
    assert_eq!(tx.final_category, Some(StatusCategory::Warning));
    assert_eq!(store.stats().unmatched_responses, 0);
    assert_eq!(store.stats().warnings, 1);

    let resp = responses(&store)
        .into_iter()
        .find(|r| r.status == 202)
        .unwrap();
    let outcome = resp.stow.as_ref().unwrap();
    assert_eq!(outcome.stored.len(), 1);
    assert_eq!(outcome.failed[0].sop_instance.as_deref(), Some("1.2.3.2"));
    assert_eq!(outcome.failed[0].reason, Some(0xA700));
    assert_eq!(
        describe_http_response(resp).category,
        StatusCategory::Warning
    );

    let captured = captured_instances(&store, Scope::All);
    let uids: Vec<_> = captured
        .iter()
        .filter_map(|c| c.sop_instance.as_deref())
        .collect();
    assert_eq!(uids, ["1.2.3.1", "1.2.3.2"]);
    assert_eq!(captured[0].sop_class.as_deref(), Some(CT_STORAGE));
    assert!(store.stats().spilled_bytes > 8_000);

    let s = dicom_trace::stats::statistics(&store);
    let op = s
        .ops
        .iter()
        .find(|o| o.op == Operation::Http(WebService::Stow))
        .unwrap();
    assert_eq!((op.requests, op.answered, op.warnings), (1, 1, 1));
    assert!(op.request_bytes > 8_000);

    let report = connection_report(&store, store.connections()[0].meta.id);
    assert!(report.contains("failed: 1.2.3.2"), "{report}");

    // Filed under the study the instances belong to, the early 100
    // Continue included.
    let studies = store.web_studies();
    assert_eq!(studies.len(), 1);
    assert_eq!(studies[0].study_uid.as_deref(), Some("1.2.99"));
    assert_eq!((studies[0].events.len(), studies[0].warnings), (3, 1));
    assert_eq!(store.web_study_label(0), "PAT9");
}

#[test]
fn pipelined_requests_pair_in_order() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_103, 80);
    c.handshake(&mut cap);
    let mut both = request("GET", "/studies?PatientID=X", &[], b"");
    both.extend(request(
        "GET",
        "/studies/1.2",
        &[("Accept", "multipart/related; type=\"application/dicom\"")],
        b"",
    ));
    c.send(&mut cap, true, &both);
    cap.advance(4);
    let wado = multipart("zz", &[&part10("1.2.3.9", 4_000)]);
    let mut answers = response("204 No Content", &[], b"");
    answers.extend(response(
        "200 OK",
        &[(
            "Content-Type",
            "multipart/related; type=\"application/dicom\"; boundary=zz",
        )],
        &wado,
    ));
    c.send(&mut cap, false, &answers);
    c.fin(&mut cap);

    let store = cap.decode();
    let txs = store.transactions();
    assert_eq!(txs.len(), 2);
    assert_eq!(
        txs[0].op,
        Operation::Http(WebService::Qido(QueryLevel::Studies))
    );
    assert_eq!(txs[0].final_status, Some(204));
    assert_eq!(
        txs[1].op,
        Operation::Http(WebService::Wado(WadoKind::Instances))
    );
    assert_eq!(txs[1].final_status, Some(200));
    let r = responses(&store);
    assert_eq!((r[0].seq, r[1].seq), (Some(0), Some(1)));
    assert_eq!(r[1].body.instances().len(), 1);
    assert!(describe_http_response(r[0]).text.contains("no matches"));
}

#[test]
fn chunked_response_cut_by_gap_then_next_exchange_decodes() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_104, PORT);
    c.handshake(&mut cap);
    c.send(&mut cap, true, &request("GET", "/studies", &[], b""));
    let big = qido_json(&["PATIENT"; 200]);
    let frames = c.segments(
        &cap,
        false,
        &response(
            "200 OK",
            &[
                ("Content-Type", "application/dicom+json"),
                ("Transfer-Encoding", "chunked"),
            ],
            &chunked(big.as_bytes(), 1000),
        ),
    );
    let lost = frames.len() / 2;
    for (i, f) in frames.into_iter().enumerate() {
        if i != lost {
            cap.push_frame(f);
        }
    }
    cap.advance(3_000); // past the gap timeout
    c.send(
        &mut cap,
        true,
        &request("GET", "/studies/1.2/series", &[], b""),
    );
    c.send(
        &mut cap,
        false,
        &response(
            "200 OK",
            &[("Content-Type", "application/dicom+json")],
            b"[]",
        ),
    );
    c.fin(&mut cap);

    let store = cap.decode();
    assert!(store.events().iter().any(|e| matches!(
        e.kind,
        EventKind::Desync {
            bytes_missing: 1460,
            ..
        }
    )));
    assert!(store.connections()[0].desynced());
    let r = responses(&store);
    assert_eq!(r.len(), 2);
    assert!(r[0].body.problem.as_deref().unwrap().contains("gap"));
    let txs = store.transactions();
    assert_eq!(
        txs[1].op,
        Operation::Http(WebService::Qido(QueryLevel::Series))
    );
    assert_eq!(txs[1].final_status, Some(200));
    assert!(matches!(
        r[1].body.content,
        BodyContent::DicomJson { datasets: 0, .. }
    ));
}

#[test]
fn length_framed_body_stays_in_sync_across_a_gap() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_105, PORT);
    c.handshake(&mut cap);
    c.send(&mut cap, true, &request("GET", "/rs/bulkdata/x", &[], b""));
    let frames = c.segments(
        &cap,
        false,
        &response(
            "200 OK",
            &[("Content-Type", "application/octet-stream")],
            &vec![0x55u8; 20_000],
        ),
    );
    let lost = frames.len() / 2;
    for (i, f) in frames.into_iter().enumerate() {
        if i != lost {
            cap.push_frame(f);
        }
    }
    cap.advance(3_000);
    c.send(&mut cap, true, &request("GET", "/studies", &[], b""));
    c.send(&mut cap, false, &response("204 No Content", &[], b""));
    c.fin(&mut cap);

    let store = cap.decode();
    assert!(
        protocol_errors(&store).is_empty(),
        "{:?}",
        protocol_errors(&store)
    );
    let r = responses(&store);
    assert_eq!(r.len(), 2);
    assert_eq!(r[0].body.wire_len, 20_000);
    assert!(r[0].body.problem.as_deref().unwrap().contains("missing"));
    assert_eq!((r[1].seq, r[1].status), (Some(1), 204));
}

#[test]
fn mid_stream_join_on_an_http_port() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_106, PORT);
    // No handshake: the capture starts inside an upload and its response.
    c.send(&mut cap, true, &[b'x'; 700]);
    c.send(&mut cap, false, b"tail of an earlier response body\r\n");
    cap.advance(2);
    c.send(
        &mut cap,
        true,
        &request("GET", "/dicom-web/series?Modality=CT", &[], b""),
    );
    c.send(
        &mut cap,
        false,
        &response(
            "200 OK",
            &[("Content-Type", "application/dicom+json")],
            qido_json(&["A"]).as_bytes(),
        ),
    );
    c.fin(&mut cap);

    let store = cap.decode();
    let conn = &store.connections()[0];
    assert_eq!(conn.meta.protocol, Protocol::Http);
    assert!(conn.meta.joined_mid_stream);
    assert_eq!(conn.meta.server.port(), PORT);
    let txs = store.transactions();
    assert_eq!(txs.len(), 1);
    assert_eq!(
        txs[0].op,
        Operation::Http(WebService::Qido(QueryLevel::Series))
    );
    assert_eq!(txs[0].final_status, Some(200));
}

#[test]
fn http_on_any_port_and_plain_requests() {
    let mut cap = Capture::new();
    let mut c = Conn::new(50_107, 9999);
    c.handshake(&mut cap);
    c.send(&mut cap, true, &request("GET", "/index.html", &[], b""));
    c.send(
        &mut cap,
        false,
        &response(
            "404 Not Found",
            &[("Content-Type", "text/html")],
            b"<h1>no</h1>",
        ),
    );
    c.fin(&mut cap);

    let store = cap.decode();
    assert_eq!(store.events()[0].kind.label(), "GET");
    let r = responses(&store)[0];
    assert!(matches!(r.body.content, BodyContent::Text { .. }));
    let info = describe_http_response(r);
    assert_eq!(info.category, StatusCategory::Failure);
    assert_eq!(store.stats().failures, 1);
    assert_eq!(store.connections()[0].stats.failed, 1);
}

/// The browser's DICOMweb client retrieves a series over parallel
/// connections and reuses them for another study: the store files the
/// traffic by study, labelled with the patient a QIDO-RS result named.
#[test]
fn traffic_is_filed_by_study_across_connections() {
    let mut cap = Capture::new();
    let mut a = Conn::new(50_200, PORT);
    let mut b = Conn::new(50_201, PORT);
    a.handshake(&mut cap);
    b.handshake(&mut cap);
    let study_json = r#"[{"0020000D":{"vr":"UI","Value":["1.2.7"]},"00100010":{"vr":"PN","Value":[{"Alphabetic":"Doe^Jane"}]},"00100020":{"vr":"LO","Value":["P7"]},"00080061":{"vr":"CS","Value":["CT","RTSTRUCT"]}}]"#;
    let json = [("Content-Type", "application/dicom+json")];
    a.send(
        &mut cap,
        true,
        &request("GET", "/rs/studies?PatientID=P7", &[], b""),
    );
    a.send(
        &mut cap,
        false,
        &response("200 OK", &json, study_json.as_bytes()),
    );
    // Two instances of study 1.2.7 at once, one per connection.
    let wado = |uid: &str| {
        response(
            "200 OK",
            &[(
                "Content-Type",
                "multipart/related; type=\"application/dicom\"; boundary=q",
            )],
            &multipart("q", &[&part10(uid, 100)]),
        )
    };
    a.send(
        &mut cap,
        true,
        &request(
            "GET",
            "/rs/studies/1.2.7/series/1.3/instances/1.4.1",
            &[],
            b"",
        ),
    );
    b.send(
        &mut cap,
        true,
        &request(
            "GET",
            "/rs/studies/1.2.7/series/1.3/instances/1.4.2",
            &[],
            b"",
        ),
    );
    b.send(&mut cap, false, &wado("1.4.2"));
    a.send(&mut cap, false, &wado("1.4.1"));
    // Connection b, kept alive, then serves another study.
    b.send(
        &mut cap,
        true,
        &request("GET", "/rs/studies/9.9/series", &[], b""),
    );
    b.send(&mut cap, false, &response("404 Not Found", &[], b""));
    a.fin(&mut cap);
    b.fin(&mut cap);

    let store = cap.decode();
    let studies = store.web_studies();
    assert_eq!(studies.len(), 3, "{studies:#?}");
    let find = |uid: Option<&str>| {
        studies
            .iter()
            .position(|s| s.study_uid.as_deref() == uid)
            .unwrap()
    };
    let (search, s7, s9) = (find(None), find(Some("1.2.7")), find(Some("9.9")));
    assert_eq!(store.web_study_label(search), "Searches and other requests");
    assert_eq!(store.web_study_label(s7), "Doe^Jane (P7) · CT, RTSTRUCT");
    assert_eq!(store.web_study_label(s9), "Study 9.9");
    let s = &studies[s7];
    assert_eq!((s.requests, s.events.len(), s.connections.len()), (2, 4, 2));
    assert!(s.events.windows(2).all(|w| w[0] < w[1]));
    assert_eq!((studies[s9].requests, studies[s9].failed), (1, 1));
    // Responses follow their request.
    for e in &s.events {
        assert_eq!(store.web_study_of(*e), Some(s7));
    }
    let instances = captured_instances(&store, Scope::Events(&s.events));
    assert_eq!(instances.len(), 2);
    let report = study_report(&store, s7);
    assert!(report.contains("Doe^Jane (P7)"), "{report}");
    assert!(
        report.contains("[conn #1]") && report.contains("[conn #2]"),
        "{report}"
    );
    assert!(report.contains("Summary: 2 requests, 0 failed"));
}
