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
