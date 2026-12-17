//! The audit trail end to end: queue → sender → an in-process TLS syslog
//! repository that requires a client certificate signed by a test CA.

use std::io::Read;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};

use super::*;
use crate::config::AuditTransport;

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("audit-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Pki {
    ca: CertificateDer<'static>,
    server_chain: Vec<CertificateDer<'static>>,
    server_key: PrivateKeyDer<'static>,
    client_cert: PathBuf,
    client_key: PathBuf,
}

fn pki(dir: &Path) -> Pki {
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose,
    };
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "audit test CA");
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::from_params(&ca_params, &ca_key);

    let server_key = KeyPair::generate().unwrap();
    let mut server_params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let server = server_params.signed_by(&server_key, &issuer).unwrap();

    let client_key = KeyPair::generate().unwrap();
    let mut client_params = CertificateParams::new(Vec::new()).unwrap();
    client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    client_params
        .distinguished_name
        .push(DnType::CommonName, "audit test client");
    let client = client_params.signed_by(&client_key, &issuer).unwrap();

    let client_cert = dir.join("client.pem");
    let client_key_path = dir.join("client-key.pem");
    std::fs::write(&client_cert, client.pem()).unwrap();
    std::fs::write(&client_key_path, client_key.serialize_pem()).unwrap();
    Pki {
        ca: ca.der().clone(),
        server_chain: vec![server.der().clone()],
        server_key: PrivateKeyDer::from_pem_slice(server_key.serialize_pem().as_bytes()).unwrap(),
        client_cert,
        client_key: client_key_path,
    }
}

fn roots(pki: &Pki) -> Arc<RootCertStore> {
    let mut roots = RootCertStore::empty();
    roots.add(pki.ca.clone()).unwrap();
    Arc::new(roots)
}

/// Client configuration trusting only the test CA (instead of the OS roots
/// and the user's pinned certificates).
fn test_tls(pki: &Pki) -> TlsConfigFn {
    let roots = roots(pki);
    Arc::new(
        move |identity: Option<crate::backend::tls::ClientIdentity>| {
            let builder = rustls::ClientConfig::builder_with_provider(provider())
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .with_root_certificates(Arc::clone(&roots));
            let config = match identity {
                Some(id) => builder
                    .with_client_auth_cert(id.cert_chain, id.key)
                    .map_err(|e| e.to_string())?,
                None => builder.with_no_client_auth(),
            };
            Ok(Arc::new(config))
        },
    )
}

/// A TLS syslog repository on `port` that requires a client certificate
/// from the test CA. Received messages (octet-counting removed) arrive on the
/// returned channel. Stops when `stop` is set.
fn repository(pki: &Pki, listener: TcpListener, stop: Arc<AtomicBool>) -> Receiver<String> {
    let verifier = WebPkiClientVerifier::builder_with_provider(roots(pki), provider())
        .build()
        .unwrap();
    let config = Arc::new(
        ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(pki.server_chain.clone(), pki.server_key.clone_key())
            .unwrap(),
    );
    listener.set_nonblocking(true).unwrap();
    let (tx, rx) = channel();
    thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            let Ok((tcp, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            tcp.set_nonblocking(false).unwrap();
            tcp.set_read_timeout(Some(Duration::from_millis(200)))
                .unwrap();
            let conn = ServerConnection::new(Arc::clone(&config)).unwrap();
            let mut stream = StreamOwned::new(conn, tcp);
            // Octet counting: "LEN SP MSG".
            let mut pending = Vec::new();
            let mut buf = [0u8; 4096];
            while !stop.load(Ordering::SeqCst) {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => pending.extend_from_slice(&buf[..n]),
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break, // e.g. the client presented no certificate
                }
                while let Some(space) = pending.iter().position(|&b| b == b' ') {
                    let len: usize = std::str::from_utf8(&pending[..space])
                        .unwrap()
                        .parse()
                        .unwrap();
                    if pending.len() < space + 1 + len {
                        break;
                    }
                    let msg = pending[space + 1..space + 1 + len].to_vec();
                    pending.drain(..space + 1 + len);
                    let _ = tx.send(String::from_utf8(msg).unwrap());
                }
            }
        }
    });
    rx
}

fn settings(port: u16, pki: Option<&Pki>) -> AtnaSettings {
    AtnaSettings {
        enabled: true,
        arr_host: "localhost".to_owned(),
        arr_port: port,
        transport: AuditTransport::Tls,
        tls_client_cert: pki.map(|p| p.client_cert.display().to_string()),
        tls_client_key: pki.map(|p| p.client_key.display().to_string()),
        ..AtnaSettings::default()
    }
}

/// A `Shared` with its queue in `dir` and its sender thread running.
fn start(dir: &Path, settings: AtnaSettings, tls: TlsConfigFn) -> (Arc<Shared>, Receiver<()>) {
    let mut shared = Shared::new(settings, dir.join(QUEUE_FILE));
    shared.tls_config = tls;
    let shared = Arc::new(shared);
    let (tx, rx) = channel();
    let s = Arc::clone(&shared);
    thread::spawn(move || sender::run(s, tx));
    (shared, rx)
}

fn stop(shared: &Shared, done: Receiver<()>) {
    lock(&shared.wake).stop = Some(Instant::now());
    shared.notify();
    done.recv_timeout(Duration::from_secs(20))
        .expect("sender stops");
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn alert(kind: AlertKind, outcome: Outcome) -> AuditEvent {
    AuditEvent::security_alert(kind, outcome, AlertSubject::Node("peer:1".to_owned()), "x")
}

#[test]
fn messages_arrive_framed_and_in_order() {
    let dir = temp_dir();
    let pki = pki(&dir);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let halt = Arc::new(AtomicBool::new(false));
    let received = repository(&pki, listener, Arc::clone(&halt));

    let (shared, done) = start(&dir, settings(port, Some(&pki)), test_tls(&pki));
    shared.emit(&AuditEvent::ApplicationActivity {
        start: true,
        note: None,
    });
    shared.emit(&alert(AlertKind::SecurityConfiguration, Outcome::Success));
    shared.emit(&alert(
        AlertKind::NodeAuthentication,
        Outcome::SeriousFailure,
    ));

    let msgs: Vec<String> = (0..3)
        .map(|_| {
            received
                .recv_timeout(Duration::from_secs(20))
                .expect("message")
        })
        .collect();
    let types: Vec<&str> = msgs
        .iter()
        .map(|m| {
            ["110120", "110129", "110126"]
                .into_iter()
                .find(|c| m.contains(&format!("EventTypeCode csd-code=\"{c}\"")))
                .expect("known event type")
        })
        .collect();
    assert_eq!(types, ["110120", "110129", "110126"]);
    assert!(msgs[0].starts_with("<85>1 "), "{}", msgs[0]);
    assert!(msgs[2].starts_with("<84>1 "), "a failure is a warning");
    assert!(msgs[0].contains(" dicom_browser ") && msgs[0].contains(" IHE+RFC-3881 - <?xml"));
    wait_for("the queue to empty", || lock(&shared.status).backlog == 0);
    assert_eq!(lock(&shared.status).link, LinkState::Connected);

    stop(&shared, done);
    halt.store(true, Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_repository_requiring_a_client_certificate_rejects_a_sender_without_one() {
    let dir = temp_dir();
    let pki = pki(&dir);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let halt = Arc::new(AtomicBool::new(false));
    let received = repository(&pki, listener, Arc::clone(&halt));

    let (shared, done) = start(&dir, settings(port, None), test_tls(&pki));
    shared.emit(&alert(AlertKind::NetworkConfiguration, Outcome::Success));
    wait_for("the link to fail", || {
        matches!(lock(&shared.status).link, LinkState::Failing(_))
    });
    assert!(received.recv_timeout(Duration::from_millis(500)).is_err());
    assert_eq!(
        lock(&shared.status).backlog,
        1,
        "a rejected message stays queued"
    );

    stop(&shared, done);
    halt.store(true, Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_backlog_drains_when_the_repository_comes_up_late() {
    let dir = temp_dir();
    let pki = pki(&dir);
    let port = free_port();
    let (shared, done) = start(&dir, settings(port, Some(&pki)), test_tls(&pki));
    shared.emit(&alert(AlertKind::SecurityConfiguration, Outcome::Success));
    shared.emit(&alert(AlertKind::NetworkConfiguration, Outcome::Success));
    wait_for("the link to fail", || {
        matches!(lock(&shared.status).link, LinkState::Failing(_))
    });
    assert_eq!(lock(&shared.status).backlog, 2);

    let listener = TcpListener::bind(("127.0.0.1", port)).expect("port still free");
    let halt = Arc::new(AtomicBool::new(false));
    let received = repository(&pki, listener, Arc::clone(&halt));
    for _ in 0..2 {
        received
            .recv_timeout(Duration::from_secs(20))
            .expect("queued message sent once the repository is up");
    }
    wait_for("the queue to empty", || lock(&shared.status).backlog == 0);

    stop(&shared, done);
    halt.store(true, Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(dir);
}

/// The event types queued so far, oldest first.
fn queued_types(shared: &Shared) -> Vec<String> {
    let Some(q) = shared.queue_if_open() else {
        return Vec::new();
    };
    q.peek(100)
        .unwrap()
        .iter()
        .map(|m| {
            let doc = roxmltree::Document::parse(&m.xml).unwrap();
            doc.descendants()
                .find(|n| n.has_tag_name("EventTypeCode"))
                .and_then(|n| n.attribute("csd-code"))
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[test]
fn nothing_is_recorded_while_atna_mode_is_off() {
    let dir = temp_dir();
    let shared = Shared::new(AtnaSettings::default(), dir.join(QUEUE_FILE));
    shared.emit(&alert(AlertKind::SecurityConfiguration, Outcome::Success));
    assert!(
        !dir.join(QUEUE_FILE).exists(),
        "no queue file for a user who never enabled ATNA"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn switching_the_mode_and_changing_settings_are_audited() {
    let dir = temp_dir();
    let shared = Shared::new(AtnaSettings::default(), dir.join(QUEUE_FILE));
    let mut s = settings(6514, None);
    shared.reconfigure(&s);
    s.arr_host = "arr2.example".to_owned();
    shared.reconfigure(&s);
    shared.reconfigure(&s); // unchanged: nothing
    s.enabled = false;
    shared.reconfigure(&s);
    shared.emit(&alert(AlertKind::SecurityConfiguration, Outcome::Success));
    assert_eq!(
        queued_types(&shared),
        ["110134", "110129", "110133"],
        "started, configuration changed, stopped; nothing after switching off"
    );
    let q = shared.queue_if_open().unwrap();
    let changed = &q.peek(3).unwrap()[1].xml;
    let doc = roxmltree::Document::parse(changed).unwrap();
    let value = doc
        .descendants()
        .find(|n| n.has_tag_name("ParticipantObjectDetail"))
        .and_then(|n| n.attribute("value"))
        .unwrap();
    use base64::Engine as _;
    let text = base64::engine::general_purpose::STANDARD
        .decode(value)
        .unwrap();
    assert_eq!(
        String::from_utf8(text).unwrap(),
        "Audit settings changed: repository host"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_overflow_is_reported_in_the_trail() {
    let dir = temp_dir();
    let mut s = settings(6514, None);
    s.queue_cap = 3;
    let shared = Shared::new(s, dir.join(QUEUE_FILE));
    for _ in 0..4 {
        shared.emit(&alert(AlertKind::NetworkConfiguration, Outcome::Success));
    }
    let q = shared.queue_if_open().unwrap();
    assert_eq!(q.dropped().unwrap(), 1);
    // The sender reports after a successful batch, i.e. with room again.
    let ids: Vec<i64> = q.peek(2).unwrap().iter().map(|m| m.id).collect();
    q.ack(&ids).unwrap();
    shared.report_overflow(&q);
    assert_eq!(q.dropped().unwrap(), 0);
    assert_eq!(queued_types(&shared).last().unwrap(), "110133");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn changed_fields_names_each_difference() {
    let a = AtnaSettings::default();
    let mut b = a.clone();
    b.arr_port = 1;
    b.msgid = "X".to_owned();
    b.tls_client_cert = Some("c".to_owned());
    assert_eq!(
        changed_fields(&a, &b),
        ["repository port", "client certificate", "syslog MSGID"]
    );
}

/// The OTLP transport (plan-70 decision 11) against an in-process collector.
#[cfg(feature = "otlp")]
mod otlp_transport {
    use chrono::TimeZone as _;
    use opentelemetry_proto::tonic::collector::logs::v1::{
        ExportLogsPartialSuccess, ExportLogsServiceRequest, ExportLogsServiceResponse,
    };
    use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
    use opentelemetry_proto::tonic::logs::v1::LogRecord;
    use prost::Message as _;

    use super::*;
    use crate::audit::otlp;
    use crate::audit::queue::QueuedMessage;

    /// How the collector answers.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Reply {
        Ok,
        Unavailable,
        /// 200, but `partial_success` rejects one record.
        RejectOne,
    }

    struct Request {
        reply: Reply,
        path: String,
        body: ExportLogsServiceRequest,
    }

    struct Collector {
        url: String,
        reply: Arc<Mutex<Reply>>,
        received: Arc<Mutex<Vec<Request>>>,
        stop: Arc<AtomicBool>,
    }

    impl Collector {
        fn start(reply: Reply) -> Self {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let port = server.server_addr().to_ip().unwrap().port();
            let reply = Arc::new(Mutex::new(reply));
            let received = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let (mode, got, done) = (Arc::clone(&reply), Arc::clone(&received), Arc::clone(&stop));
            thread::spawn(move || {
                while !done.load(Ordering::SeqCst) {
                    let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(20)) else {
                        continue;
                    };
                    let mut body = Vec::new();
                    let _ = req.as_reader().read_to_end(&mut body);
                    let reply = *lock(&mode);
                    lock(&got).push(Request {
                        reply,
                        path: req.url().to_owned(),
                        body: ExportLogsServiceRequest::decode(body.as_slice()).unwrap(),
                    });
                    let response = match reply {
                        Reply::Ok => tiny_http::Response::from_data(Vec::new()),
                        Reply::Unavailable => {
                            tiny_http::Response::from_data(Vec::new()).with_status_code(503)
                        }
                        Reply::RejectOne => tiny_http::Response::from_data(
                            ExportLogsServiceResponse {
                                partial_success: Some(ExportLogsPartialSuccess {
                                    rejected_log_records: 1,
                                    error_message: "record too large".to_owned(),
                                }),
                            }
                            .encode_to_vec(),
                        ),
                    };
                    let _ = req.respond(response);
                }
            });
            Self {
                url: format!("http://127.0.0.1:{port}"),
                reply,
                received,
                stop,
            }
        }

        fn requests_with(&self, reply: Reply) -> usize {
            lock(&self.received)
                .iter()
                .filter(|r| r.reply == reply)
                .count()
        }
    }

    impl Drop for Collector {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
        }
    }

    fn otlp_settings(url: &str, pki: &Pki) -> AtnaSettings {
        AtnaSettings {
            enabled: true,
            transport: AuditTransport::Otlp,
            otlp_endpoint: Some(url.to_owned()),
            tls_client_cert: Some(pki.client_cert.display().to_string()),
            tls_client_key: Some(pki.client_key.display().to_string()),
            ..AtnaSettings::default()
        }
    }

    fn text(v: &Option<AnyValue>) -> Option<&str> {
        match v.as_ref()?.value.as_ref()? {
            any_value::Value::StringValue(s) => Some(s),
            _ => None,
        }
    }

    fn int(v: &Option<AnyValue>) -> Option<i64> {
        match v.as_ref()?.value.as_ref()? {
            any_value::Value::IntValue(n) => Some(*n),
            _ => None,
        }
    }

    fn attr<'a>(attrs: &'a [KeyValue], key: &str) -> Option<&'a Option<AnyValue>> {
        attrs.iter().find(|kv| kv.key == key).map(|kv| &kv.value)
    }

    fn row(id: i64, outcome: u8, trace: Option<(&str, &str)>) -> QueuedMessage {
        QueuedMessage {
            id,
            created: Utc.timestamp_millis_opt(1_800_000_000_123).unwrap(),
            event_id: "110114".to_owned(),
            event_type: if id == 1 {
                String::new()
            } else {
                "110122".to_owned()
            },
            action: "E".to_owned(),
            outcome,
            trace_id: trace.map(|t| t.0.to_owned()),
            span_id: trace.map(|t| t.1.to_owned()),
            xml: format!("<AuditMessage n=\"{id}\"/>"),
        }
    }

    fn context() -> otlp::Context {
        otlp::Context {
            source_id: "ws-audit".to_owned(),
            header: syslog::Header {
                hostname: "ws-01".to_owned(),
                app_name: "dicom_browser".to_owned(),
                procid: "4242".to_owned(),
                msgid: "IHE+RFC-3881".to_owned(),
            },
        }
    }

    fn records(req: &ExportLogsServiceRequest) -> Vec<&LogRecord> {
        req.resource_logs
            .iter()
            .flat_map(|r| &r.scope_logs)
            .flat_map(|s| &s.log_records)
            .collect()
    }

    #[test]
    fn a_record_carries_the_xml_the_event_columns_and_the_syslog_header() {
        let trace = ("0af7651916cd43dd8448eb211c80319c", "b7ad6b7169203331");
        let batch = [
            row(1, 0, None),
            row(2, 4, Some(trace)),
            row(3, 8, None),
            row(4, 12, None),
        ];
        let now = Utc.timestamp_millis_opt(1_800_000_009_000).unwrap();
        let req = otlp::request(&batch, &context(), now);

        let rl = &req.resource_logs[0];
        let resource = &rl.resource.as_ref().unwrap().attributes;
        assert_eq!(
            text(attr(resource, "service.name").unwrap()),
            Some("dicom_browser")
        );
        assert!(attr(resource, "service.instance.id").is_some());
        let scope = rl.scope_logs[0].scope.as_ref().unwrap();
        assert_eq!(scope.name, "dicom_browser.audit");

        let recs = records(&req);
        assert_eq!(recs.len(), 4);
        let r = recs[1];
        // The body is exactly the XML the syslog transport would carry.
        assert_eq!(text(&r.body), Some(batch[1].xml.as_str()));
        let syslog_msg = syslog::message(&context().header, &batch[1].xml, batch[1].created, 4);
        assert!(
            String::from_utf8(syslog_msg)
                .unwrap()
                .ends_with(&batch[1].xml)
        );
        assert_eq!(r.event_name, "dicom.audit");
        assert_eq!(r.time_unix_nano, 1_800_000_000_123_000_000, "EventDateTime");
        assert_eq!(r.observed_time_unix_nano, 1_800_000_009_000_000_000);
        let a = &r.attributes;
        assert_eq!(
            text(attr(a, "dicom.audit.event_id").unwrap()),
            Some("110114")
        );
        assert_eq!(
            text(attr(a, "dicom.audit.event_type").unwrap()),
            Some("110122")
        );
        assert_eq!(text(attr(a, "dicom.audit.action").unwrap()), Some("E"));
        assert_eq!(int(attr(a, "dicom.audit.outcome").unwrap()), Some(4));
        assert_eq!(
            text(attr(a, "dicom.audit.source_id").unwrap()),
            Some("ws-audit")
        );
        assert_eq!(text(attr(a, "appname").unwrap()), Some("dicom_browser"));
        assert_eq!(text(attr(a, "hostname").unwrap()), Some("ws-01"));
        assert_eq!(text(attr(a, "proc_id").unwrap()), Some("4242"));
        assert_eq!(text(attr(a, "msg_id").unwrap()), Some("IHE+RFC-3881"));
        assert_eq!(
            int(attr(a, "priority").unwrap()),
            Some(84),
            "the syslog PRI"
        );
        assert_eq!(
            int(attr(recs[0].attributes.as_slice(), "priority").unwrap()),
            Some(85)
        );
        assert!(
            attr(&recs[0].attributes, "dicom.audit.event_type").is_none(),
            "no EventTypeCode, no attribute"
        );

        // Trace and span IDs only where the row has them.
        assert_eq!(hex::encode(&r.trace_id), trace.0);
        assert_eq!(hex::encode(&r.span_id), trace.1);
        for r in [recs[0], recs[2], recs[3]] {
            assert!(r.trace_id.is_empty() && r.span_id.is_empty());
        }

        let severities: Vec<(i32, &str)> = recs
            .iter()
            .map(|r| (r.severity_number, r.severity_text.as_str()))
            .collect();
        assert_eq!(
            severities,
            [(9, "INFO"), (13, "WARN"), (17, "ERROR"), (17, "ERROR")],
            "outcome 0 / 4 / 8 / 12"
        );
    }

    #[test]
    fn a_partial_success_that_rejects_records_is_not_an_acknowledgement() {
        let encode = |rejected, message: &str| {
            ExportLogsServiceResponse {
                partial_success: Some(ExportLogsPartialSuccess {
                    rejected_log_records: rejected,
                    error_message: message.to_owned(),
                }),
            }
            .encode_to_vec()
        };
        assert!(
            otlp::accepted(&[], 3).is_ok(),
            "an empty body is full success"
        );
        assert!(
            otlp::accepted(&encode(0, "slow down"), 3).is_ok(),
            "a warning only"
        );
        let e = otlp::accepted(&encode(2, "too large"), 3).unwrap_err();
        assert!(
            e.contains("rejected 2 of 3") && e.contains("too large"),
            "{e}"
        );
    }

    #[test]
    fn the_collector_link_needs_https_and_a_client_identity() {
        let dir = temp_dir();
        let pki = pki(&dir);
        let s = otlp_settings("http://127.0.0.1:4318", &pki);
        let e = otlp::Exporter::new(&s, false).err().unwrap();
        assert!(e.contains("https"), "{e}");
        assert!(
            otlp::Exporter::new(&s, true).is_ok(),
            "the tests' loopback exception"
        );
        let mut s = otlp_settings("https://otel.example:4318", &pki);
        s.tls_client_cert = None;
        let e = otlp::Exporter::new(&s, false).err().unwrap();
        assert!(e.contains("client certificate"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn batches_are_kept_until_the_collector_takes_them_all() {
        let dir = temp_dir();
        let pki = pki(&dir);
        let collector = Collector::start(Reply::Unavailable);
        let mut shared = Shared::new(otlp_settings(&collector.url, &pki), dir.join(QUEUE_FILE));
        shared.otlp_loopback_http = true;
        let shared = Arc::new(shared);
        let (tx, done) = channel();
        let s = Arc::clone(&shared);
        thread::spawn(move || sender::run(s, tx));

        shared.emit(&alert(AlertKind::SecurityConfiguration, Outcome::Success));
        shared.emit(&alert(
            AlertKind::NodeAuthentication,
            Outcome::SeriousFailure,
        ));
        wait_for("a 503", || collector.requests_with(Reply::Unavailable) > 0);
        wait_for("the link to fail", || {
            matches!(lock(&shared.status).link, LinkState::Failing(_))
        });
        assert_eq!(lock(&shared.status).backlog, 2, "kept after a 503");

        *lock(&collector.reply) = Reply::RejectOne;
        shared.notify(); // skip the backoff
        wait_for("a partial rejection", || {
            collector.requests_with(Reply::RejectOne) > 0
        });
        wait_for(
            "the failure to be reported",
            || matches!(&lock(&shared.status).link, LinkState::Failing(e) if e.contains("rejected")),
        );
        assert_eq!(
            lock(&shared.status).backlog,
            2,
            "kept after a partial rejection"
        );

        *lock(&collector.reply) = Reply::Ok;
        shared.notify();
        wait_for("the backlog to drain", || lock(&shared.status).backlog == 0);
        assert_eq!(lock(&shared.status).link, LinkState::Connected);

        let received = lock(&collector.received);
        let last = received.iter().rfind(|r| r.reply == Reply::Ok).unwrap();
        assert_eq!(last.path, "/v1/logs");
        let recs = records(&last.body);
        assert_eq!(recs.len(), 2, "both messages in one request");
        assert!(text(&recs[0].body).unwrap().contains("csd-code=\"110129\""));
        assert_eq!(recs[1].severity_text, "ERROR");
        drop(received);

        stop(&shared, done);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_test_button_sends_one_record_to_the_collector() {
        let dir = temp_dir();
        let pki = pki(&dir);
        let collector = Collector::start(Reply::Ok);
        let mut shared = Shared::new(otlp_settings(&collector.url, &pki), PathBuf::new());
        shared.otlp_loopback_http = true;
        let msg = send_test_with(&shared).unwrap();
        assert!(
            msg.contains("accepted") && msg.contains("/v1/logs"),
            "{msg}"
        );
        let received = lock(&collector.received);
        assert_eq!(received.len(), 1);
        assert_eq!(records(&received[0].body).len(), 1);
        drop(received);

        *lock(&collector.reply) = Reply::Unavailable;
        let e = send_test_with(&shared).unwrap_err();
        assert!(e.contains("503"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
