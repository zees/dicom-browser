//! C-ECHO (Verification) SCU.

use super::BackendError;
use super::assoc::{
    base_assoc_opts, establish_dimse_assoc, is_dimse_tls_enabled, with_read_timeout,
};
use super::pdu::{
    NO_DATASET, build_command, encode_u16, encode_ui, parse_command_field_status,
    split_command_data,
};
use crate::config::DimseConfig;
use dicom_core::VR;
use dicom_dictionary_std::{tags, uids};
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use log::{debug, error, info};
use std::time::Duration;

const CF_C_ECHO_RQ: u16 = 0x0030;
const CF_C_ECHO_RSP: u16 = 0x8030;

/// Perform a C-ECHO (Verification) to the remote SCP described by `config`.
/// Returns `Ok(())` on success or `Err(message)` on failure.
pub fn echo(config: &DimseConfig) -> Result<(), String> {
    info!(
        "DIMSE C-ECHO: address={} calling_aet={} tls={} server_name={:?} timeouts(connect={}s, response={}s)",
        config.address,
        config.calling_ae_title,
        is_dimse_tls_enabled(config),
        config.tls_server_name.as_deref().unwrap_or(""),
        config.connection_timeout_secs,
        config.response_timeout_secs,
    );

    let mut assoc = establish_dimse_assoc(
        with_read_timeout(
            base_assoc_opts(config)
                .with_abstract_syntax(uids::VERIFICATION)
                .max_pdu_length(config.max_pdu_length)
                .write_timeout(Duration::from_secs(config.connection_timeout_secs)),
            config.response_timeout_secs,
        ),
        config,
        "C-ECHO",
    )
    .map_err(|e| {
        let e = BackendError::from(e);
        error!("DIMSE C-ECHO: association failed: {}", e.0);
        e.0
    })?;
    debug!(
        "DIMSE C-ECHO: association established to {}",
        config.address
    );

    let pc = assoc
        .presentation_contexts()
        .first()
        .cloned()
        .ok_or_else(|| {
            error!(
                "DIMSE C-ECHO: no presentation context accepted (server rejected Verification?)"
            );
            "No presentation context accepted".to_owned()
        })?;
    debug!("DIMSE C-ECHO: accepted presentation context id={}", pc.id);

    let echo_rq = build_command(&[
        (
            tags::AFFECTED_SOP_CLASS_UID,
            VR::UI,
            encode_ui(uids::VERIFICATION),
        ),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_ECHO_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(1)),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(NO_DATASET)),
    ]);

    assoc
        .send(&Pdu::PData {
            data: vec![PDataValue {
                presentation_context_id: pc.id,
                value_type: PDataValueType::Command,
                is_last: true,
                data: echo_rq,
            }],
        })
        .map_err(|e| {
            error!("DIMSE C-ECHO: send C-ECHO-RQ failed: {e}");
            format!("Send C-ECHO-RQ: {e}")
        })?;
    debug!("DIMSE C-ECHO: C-ECHO-RQ sent, awaiting response");

    match assoc.receive().map_err(|e| {
        error!("DIMSE C-ECHO: receive failed: {e}");
        format!("Receive: {e}")
    })? {
        Pdu::PData { data } => {
            if let Some((_, cmd_bytes)) = split_command_data(data).0 {
                let (cf, status, _) = parse_command_field_status(&cmd_bytes).map_err(|e| {
                    error!("DIMSE C-ECHO: parse response failed: {e}");
                    format!("Parse response: {e}")
                })?;
                if cf != CF_C_ECHO_RSP {
                    error!("DIMSE C-ECHO: unexpected command field 0x{cf:04X}");
                    return Err(format!("Unexpected command field: 0x{cf:04X}"));
                }
                if status != 0x0000 {
                    error!("DIMSE C-ECHO: non-success status 0x{status:04X}");
                    return Err(format!("C-ECHO-RSP status 0x{status:04X}"));
                }
            }
        }
        other => {
            error!("DIMSE C-ECHO: unexpected PDU: {other:?}");
            return Err(format!("Unexpected PDU: {other:?}"));
        }
    }

    let _ = assoc.release();
    info!("DIMSE C-ECHO: success ({})", config.address);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    struct TestPki {
        ca_cert: PathBuf,
        server_cert: PathBuf,
        server_key: PathBuf,
        client_cert: PathBuf,
        client_key: PathBuf,
    }

    fn write(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, contents).expect("write PKI file");
        path
    }

    /// Generate a throwaway PKI in `dir`.
    ///
    /// The client certificate is signed by a CA that storescp is told to trust
    /// (`+cf`). The server certificate is *self-signed* and pinned locally,
    /// because dcmtk presents only the single certificate given to `+tls` —
    /// pinning a CA would not match anything in the chain it sends.
    fn write_test_pki(dir: &Path) -> TestPki {
        use rcgen::{
            BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
            KeyPair, KeyUsagePurpose,
        };

        let ca_key = KeyPair::generate().expect("CA key");
        let mut ca_params = CertificateParams::new(Vec::new()).expect("CA params");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "dicom-browser test CA");
        let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign CA");

        let server_key = KeyPair::generate().expect("server key");
        let mut server_params =
            CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()])
                .expect("server params");
        server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        server_params
            .distinguished_name
            .push(DnType::CommonName, "localhost");
        let server_cert = server_params
            .self_signed(&server_key)
            .expect("self-sign server");

        let client_key = KeyPair::generate().expect("client key");
        let mut client_params = CertificateParams::new(Vec::new()).expect("client params");
        client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        client_params
            .distinguished_name
            .push(DnType::CommonName, "dicom-browser test client");
        let client_cert = client_params
            .signed_by(&client_key, &Issuer::from_params(&ca_params, &ca_key))
            .expect("sign client cert");

        TestPki {
            ca_cert: write(dir, "ca-cert.pem", &ca_cert.pem()),
            server_cert: write(dir, "server-cert.pem", &server_cert.pem()),
            server_key: write(dir, "server-key.pem", &server_key.serialize_pem()),
            client_cert: write(dir, "client-cert.pem", &client_cert.pem()),
            client_key: write(dir, "client-key.pem", &client_key.serialize_pem()),
        }
    }

    /// End-to-end check that the DIMSE backend presents its client certificate,
    /// against a dcmtk `storescp` built with TLS support (must be on PATH):
    /// `cargo test cecho_mutual_tls_against_storescp -- --ignored --test-threads=1`
    #[test]
    #[ignore = "requires dcmtk storescp with TLS support on PATH"]
    fn cecho_mutual_tls_against_storescp() {
        let dir = std::env::temp_dir().join(format!("dimse-mtls-test-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();

        // `config_dir()` — and with it the pinned-certificate bundle — is
        // derived from these variables. Redirect it so the test never touches
        // the real user configuration. Setting them is process-global, hence
        // the `--test-threads=1` in the invocation above.
        unsafe {
            #[cfg(unix)]
            std::env::set_var("XDG_CONFIG_HOME", &dir);
            #[cfg(windows)]
            std::env::set_var("APPDATA", &dir);
        }

        let pki = write_test_pki(&dir);
        crate::backend::tls::import_pem_file(&pki.server_cert)
            .expect("pin the test server certificate");

        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let mut scp = std::process::Command::new("storescp")
            .arg("+tls")
            .arg(&pki.server_key)
            .arg(&pki.server_cert)
            .arg("+cf")
            .arg(&pki.ca_cert)
            .arg("--require-peer-cert")
            .arg("--output-directory")
            .arg(&dir)
            .arg(port.to_string())
            .spawn()
            .expect("spawn storescp with TLS");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "storescp did not start"
            );
            std::thread::sleep(Duration::from_millis(50));
        }

        let mut config = DimseConfig::new(format!("STORESCP@127.0.0.1:{port}"));
        config.use_tls = true;
        config.tls_server_name = Some("localhost".to_owned());
        config.connection_timeout_secs = 5;
        config.response_timeout_secs = 5;

        // Success case first: a failed handshake could take the SCP's accept
        // loop down with it, which would make the second result meaningless.
        config.tls_client_cert = Some(pki.client_cert.display().to_string());
        config.tls_client_key = Some(pki.client_key.display().to_string());
        let with_identity = echo(&config);

        config.tls_client_cert = None;
        config.tls_client_key = None;
        let without_identity = echo(&config);

        scp.kill().ok();
        scp.wait().ok();
        std::fs::remove_dir_all(&dir).ok();

        assert!(
            with_identity.is_ok(),
            "mutual-TLS C-ECHO failed: {with_identity:?}"
        );
        // Only that it fails, not how: with TLS 1.3 the server's alert can
        // arrive after the client considers the handshake done, so the failure
        // may surface on the first PDU read rather than at establish time.
        assert!(
            without_identity.is_err(),
            "server accepted a client with no certificate — is --require-peer-cert in effect?"
        );
    }
}
