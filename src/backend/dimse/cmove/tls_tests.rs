//! The C-MOVE listener over TLS (plan-70 §3, step 5): an archive pushing
//! C-STORE sub-operations plain or over TLS, with and without a client
//! certificate, in and out of ATNA mode. Certificates come from a test CA;
//! neither the system store nor the user's pinned certificates take part.

use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};

use dicom_ul::association::client::{ClientAssociation, ClientAssociationOptions};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use super::super::pdu::{build_command, encode_ae, encode_u16, encode_ui};
use super::*;
use crate::backend::tls::{ClientIdentity, server_config_with};

const CT_IMAGE: &str = "1.2.840.10008.5.1.4.1.1.2";
const MOVE_AET: &str = "BROWSER_MOVE";
const MSG_ID: u16 = 7;

/// A certificate with its key.
struct Cert {
    der: CertificateDer<'static>,
    pem: String,
    key: KeyPair,
}

impl Cert {
    fn identity(&self) -> ClientIdentity {
        ClientIdentity {
            cert_chain: vec![self.der.clone()],
            key: PrivateKeyDer::from_pem_slice(self.key.serialize_pem().as_bytes()).unwrap(),
        }
    }
}

struct Pki {
    ca: CertificateDer<'static>,
    ca_pem: String,
    /// The browser's site certificate: presented by the listener.
    browser: Cert,
    /// The archive's client certificate, from the same CA.
    archive: Cert,
}

fn leaf(
    name: &str,
    purposes: Vec<ExtendedKeyUsagePurpose>,
    issuer: Option<&Issuer<'_, &KeyPair>>,
) -> Cert {
    leaf_with(name, purposes, issuer, |_| {})
}

fn leaf_with(
    name: &str,
    purposes: Vec<ExtendedKeyUsagePurpose>,
    issuer: Option<&Issuer<'_, &KeyPair>>,
    adjust: impl FnOnce(&mut CertificateParams),
) -> Cert {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
    params.extended_key_usages = purposes;
    adjust(&mut params);
    params.distinguished_name.push(DnType::CommonName, name);
    let cert = match issuer {
        Some(issuer) => params.signed_by(&key, issuer).unwrap(),
        None => params.self_signed(&key).unwrap(),
    };
    Cert {
        der: cert.der().clone(),
        pem: cert.pem(),
        key,
    }
}

fn pki() -> Pki {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "site CA");
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::from_params(&ca_params, &ca_key);
    use ExtendedKeyUsagePurpose::{ClientAuth, ServerAuth};
    Pki {
        ca: ca.der().clone(),
        ca_pem: ca.pem(),
        browser: leaf("localhost", vec![ServerAuth, ClientAuth], Some(&issuer)),
        archive: leaf("archive", vec![ClientAuth], Some(&issuer)),
    }
}

/// The listener's TLS setup over the test CA, with `pinned` standing in for
/// `trusted_certs.pem`.
fn scp_tls(pki: &Pki, pinned: &[CertificateDer<'static>]) -> ScpTls {
    let build = |required| {
        server_config_with(
            pki.browser.identity(),
            required,
            vec![pki.ca.clone()],
            pinned,
        )
    };
    ScpTls {
        optional: build(false).unwrap(),
        required: build(true),
    }
}

/// A running listener; stops when dropped.
struct Listener {
    port: u16,
    arrivals: Receiver<MoveEvent>,
    _scp: Arc<SharedCmoveScp>,
    _stop: std::sync::mpsc::SyncSender<()>,
}

fn listen(tls: Option<ScpTls>, atna_mode: fn() -> bool) -> Listener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let scp = Arc::new(SharedCmoveScp {
        channels: Mutex::new(HashMap::new()),
    });
    let (tx, arrivals) = channel();
    scp.channels.lock().unwrap().insert(
        MSG_ID,
        MoveSink {
            tx,
            keep_bytes: false,
        },
    );
    let (stop, stop_rx) = std::sync::mpsc::sync_channel(0);
    let thread_scp = Arc::clone(&scp);
    let tls = tls.map(|t| Arc::new(Ok(t)));
    std::thread::spawn(move || {
        accept_cmove_scp_connections(
            listener,
            MOVE_AET.to_owned(),
            16384,
            thread_scp,
            tls,
            atna_mode,
            stop_rx,
        );
    });
    Listener {
        port,
        arrivals,
        _scp: scp,
        _stop: stop,
    }
}

fn archive_options() -> ClientAssociationOptions<'static> {
    ClientAssociationOptions::new()
        .calling_ae_title("ARCHIVE")
        .called_ae_title(MOVE_AET)
        .with_abstract_syntax(CT_IMAGE)
}

/// The archive's TLS client: trusts the test CA, presents `cert` if given.
fn archive_tls(pki: &Pki, cert: Option<&Cert>) -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(pki.ca.clone()).unwrap();
    let builder = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots);
    Arc::new(match cert {
        Some(c) => {
            let id = c.identity();
            builder
                .with_client_auth_cert(id.cert_chain, id.key)
                .unwrap()
        }
        None => builder.with_no_client_auth(),
    })
}

/// Push one CT instance as a C-MOVE sub-operation; `Err` when the
/// association or the store failed.
fn push_one<S>(mut assoc: ClientAssociation<S>, sop_uid: &str) -> Result<(), String>
where
    S: CloseSocket + Read + Write,
{
    let pc = assoc.presentation_contexts()[0].clone();
    let instance = InMemDicomObject::from_element_iter([
        DataElement::new(tags::SOP_CLASS_UID, VR::UI, CT_IMAGE),
        DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, sop_uid),
        DataElement::new(tags::MODALITY, VR::CS, "CT"),
    ]);
    let rq = build_command(&[
        (tags::AFFECTED_SOP_CLASS_UID, VR::UI, encode_ui(CT_IMAGE)),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_STORE_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(1)),
        (tags::PRIORITY, VR::US, encode_u16(0)),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(0x0001)),
        (tags::AFFECTED_SOP_INSTANCE_UID, VR::UI, encode_ui(sop_uid)),
        (
            tags::MOVE_ORIGINATOR_APPLICATION_ENTITY_TITLE,
            VR::AE,
            encode_ae("ARCHIVE"),
        ),
        (tags::MOVE_ORIGINATOR_MESSAGE_ID, VR::US, encode_u16(MSG_ID)),
    ]);
    assoc
        .send(&Pdu::PData {
            data: vec![
                PDataValue {
                    presentation_context_id: pc.id,
                    value_type: PDataValueType::Command,
                    is_last: true,
                    data: rq,
                },
                PDataValue {
                    presentation_context_id: pc.id,
                    value_type: PDataValueType::Data,
                    is_last: true,
                    data: encode_dataset(&instance, &pc.transfer_syntax).unwrap(),
                },
            ],
        })
        .map_err(|e| e.to_string())?;
    assoc.receive().map_err(|e| e.to_string())?;
    let _ = assoc.release();
    Ok(())
}

fn push_plain(port: u16, sop_uid: &str) -> Result<(), String> {
    let assoc = archive_options()
        .establish(format!("127.0.0.1:{port}"))
        .map_err(|e| e.to_string())?;
    push_one(assoc, sop_uid)
}

fn push_tls(port: u16, config: Arc<rustls::ClientConfig>, sop_uid: &str) -> Result<(), String> {
    let assoc = archive_options()
        .tls_config(config)
        .server_name("localhost")
        .establish_tls(format!("127.0.0.1:{port}"))
        .map_err(|e| e.to_string())?;
    push_one(assoc, sop_uid)
}

/// The SOP Instance UIDs that arrived, in order, once `n` have or after a
/// short wait.
fn arrived(listener: &Listener, n: usize) -> Vec<String> {
    let mut out = Vec::new();
    while out.len() < n {
        match listener.arrivals.recv_timeout(Duration::from_secs(10)) {
            Ok(MoveEvent::Instance(Ok((obj, _)))) => out.push(received_sop_uid(&obj).to_owned()),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    // Nothing more should come.
    while let Ok(MoveEvent::Instance(Ok((obj, _)))) =
        listener.arrivals.recv_timeout(Duration::from_millis(300))
    {
        out.push(received_sop_uid(&obj).to_owned());
    }
    out
}

#[test]
fn outside_atna_mode_a_tls_listener_takes_plain_and_tls_associations() {
    let pki = pki();
    let l = listen(Some(scp_tls(&pki, &[])), || false);
    push_plain(l.port, "1.1").expect("plain, as before step 5");
    push_tls(l.port, archive_tls(&pki, None), "1.2").expect("TLS without a client certificate");
    push_tls(l.port, archive_tls(&pki, Some(&pki.archive)), "1.3").expect("mutual TLS");
    assert_eq!(arrived(&l, 3), ["1.1", "1.2", "1.3"]);
}

#[test]
fn in_atna_mode_only_mutual_tls_is_accepted() {
    let pki = pki();
    let l = listen(Some(scp_tls(&pki, &[])), || true);
    assert!(push_plain(l.port, "2.1").is_err(), "plain refused");
    assert!(
        push_tls(l.port, archive_tls(&pki, None), "2.2").is_err(),
        "TLS without a client certificate refused"
    );
    let stranger = leaf("stranger", vec![ExtendedKeyUsagePurpose::ClientAuth], None);
    assert!(
        push_tls(l.port, archive_tls(&pki, Some(&stranger)), "2.3").is_err(),
        "a certificate from no trusted CA refused"
    );
    push_tls(l.port, archive_tls(&pki, Some(&pki.archive)), "2.4").expect("mutual TLS");
    assert_eq!(arrived(&l, 1), ["2.4"]);
}

#[test]
fn a_pinned_client_certificate_is_accepted_without_a_ca() {
    let pki = pki();
    let pinned = leaf(
        "pinned-archive",
        vec![ExtendedKeyUsagePurpose::ClientAuth],
        None,
    );
    let l = listen(
        Some(scp_tls(&pki, std::slice::from_ref(&pinned.der))),
        || true,
    );
    push_tls(l.port, archive_tls(&pki, Some(&pinned)), "3.1").expect("pinned certificate");
    assert_eq!(arrived(&l, 1), ["3.1"]);
}

#[test]
fn an_expired_pinned_client_certificate_is_refused() {
    let pki = pki();
    let expired = leaf_with(
        "expired-archive",
        vec![ExtendedKeyUsagePurpose::ClientAuth],
        None,
        |p| {
            p.not_before = rcgen::date_time_ymd(2000, 1, 1);
            p.not_after = rcgen::date_time_ymd(2001, 1, 1);
        },
    );
    // Outside ATNA mode too: a certificate that is sent is verified.
    let l = listen(
        Some(scp_tls(&pki, std::slice::from_ref(&expired.der))),
        || false,
    );
    assert!(push_tls(l.port, archive_tls(&pki, Some(&expired)), "5.1").is_err());
    assert!(arrived(&l, 0).is_empty());
}

/// dcmtk's `storescu +tls` as the archive, pushing to the listener in ATNA
/// mode: `cargo test storescu_tls_pushes_to_the_cmove_listener -- --ignored`
#[test]
#[ignore = "requires dcmtk storescu with TLS support on PATH"]
fn storescu_tls_pushes_to_the_cmove_listener() {
    let dir = std::env::temp_dir().join(format!("cmove-tls-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pki = pki();
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let ca = write("ca.pem", &pki.ca_pem);
    let cert = write("archive.pem", &pki.archive.pem);
    let key = write("archive-key.pem", &pki.archive.key.serialize_pem());
    let file = dir.join("ct.dcm");
    InMemDicomObject::from_element_iter([
        DataElement::new(tags::SOP_CLASS_UID, VR::UI, CT_IMAGE),
        DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, "6.1"),
        DataElement::new(tags::MODALITY, VR::CS, "CT"),
    ])
    .with_meta(
        dicom_object::meta::FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(CT_IMAGE)
            .media_storage_sop_instance_uid("6.1")
            .transfer_syntax("1.2.840.10008.1.2.1"),
    )
    .unwrap()
    .write_to_file(&file)
    .unwrap();

    let l = listen(Some(scp_tls(&pki, &[])), || true);
    let store = |with_identity: bool| {
        let mut cmd = std::process::Command::new("storescu");
        if with_identity {
            cmd.arg("+tls").arg(&key).arg(&cert);
        } else {
            cmd.arg("+tla");
        }
        cmd.arg("+cf")
            .arg(&ca)
            .args(["--aetitle", "ARCHIVE", "--call", MOVE_AET])
            .arg("127.0.0.1")
            .arg(l.port.to_string())
            .arg(&file)
            .status()
            .expect("run storescu")
    };
    // Without a client certificate first: ATNA mode refuses it.
    let anonymous = store(false);
    let mutual = store(true);
    let got = arrived(&l, 1);
    std::fs::remove_dir_all(&dir).ok();
    assert!(!anonymous.success(), "anonymous TLS accepted in ATNA mode");
    assert!(mutual.success(), "storescu +tls failed");
    assert_eq!(got, ["6.1"]);
}

#[test]
fn a_listener_without_tls_refuses_a_tls_association() {
    let pki = pki();
    let l = listen(None, || false);
    assert!(push_tls(l.port, archive_tls(&pki, Some(&pki.archive)), "4.1").is_err());
    push_plain(l.port, "4.2").expect("plain still served");
    assert_eq!(arrived(&l, 1), ["4.2"]);
}

#[test]
fn the_listener_offers_tls_only_for_a_tls_connection_with_a_certificate() {
    let mut config = DimseConfig::new("PACS@pacs:104");
    config.retrieve_method = crate::config::RetrieveMethod::CMove;
    assert!(
        ScpTls::for_connection(&config).unwrap().is_none(),
        "no TLS, no TLS listener"
    );
    config.use_tls = true;
    let e = ScpTls::for_connection(&config).err().unwrap();
    assert!(e.contains("certificate"), "{e}");
    config.tls_client_cert = Some("/no/such/cert.pem".to_owned());
    let e = ScpTls::for_connection(&config).err().unwrap();
    assert!(e.contains("certificate"), "{e}");
}
