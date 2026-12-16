use super::BackendError;
use crate::backend::tls;
use crate::config::{DimseConfig, resolve_uid_manufacturer};
use dicom_ul::association::client::{ClientAssociation, ClientAssociationOptions, TlsStream};
use dicom_ul::pdu::{Pdu, PresentationContextNegotiated};
use log::{debug, error, info};
use std::time::Duration;

/// UID root of every SOP class defined by the DICOM Standard; anything else is
/// vendor-private and may well be unknown to a peer.
const DICOM_STANDARD_UID_ROOT: &str = "1.2.840.10008";

pub(super) enum DimseClientAssociation {
    Plain(ClientAssociation<std::net::TcpStream>),
    Tls(Box<ClientAssociation<TlsStream>>),
}

impl DimseClientAssociation {
    pub(super) fn presentation_contexts(&self) -> &[PresentationContextNegotiated] {
        match self {
            DimseClientAssociation::Plain(a) => a.presentation_contexts(),
            DimseClientAssociation::Tls(a) => a.presentation_contexts(),
        }
    }

    /// Maximum PDU length the peer declared it can receive (A-ASSOCIATE-AC).
    pub(super) fn acceptor_max_pdu_length(&self) -> u32 {
        match self {
            DimseClientAssociation::Plain(a) => a.acceptor_max_pdu_length(),
            DimseClientAssociation::Tls(a) => a.acceptor_max_pdu_length(),
        }
    }

    pub(super) fn send(&mut self, pdu: &Pdu) -> Result<(), String> {
        match self {
            DimseClientAssociation::Plain(a) => a.send(pdu).map_err(|e| e.to_string()),
            DimseClientAssociation::Tls(a) => a.send(pdu).map_err(|e| e.to_string()),
        }
    }

    pub(super) fn receive(&mut self) -> Result<Pdu, String> {
        match self {
            DimseClientAssociation::Plain(a) => a.receive().map_err(|e| e.to_string()),
            DimseClientAssociation::Tls(a) => a.receive().map_err(|e| e.to_string()),
        }
    }

    /// Change the socket read timeout of an established association (`None`:
    /// block indefinitely). Only between PDUs.
    pub(super) fn set_read_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            DimseClientAssociation::Plain(a) => a.inner_stream().set_read_timeout(timeout),
            DimseClientAssociation::Tls(a) => a.inner_stream().sock.set_read_timeout(timeout),
        }
    }

    pub(super) fn release(self) -> Result<(), String> {
        match self {
            DimseClientAssociation::Plain(a) => a.release().map_err(|e| e.to_string()),
            DimseClientAssociation::Tls(a) => a.release().map_err(|e| e.to_string()),
        }
    }

    pub(super) fn abort(self) -> Result<(), String> {
        match self {
            DimseClientAssociation::Plain(a) => a.abort().map_err(|e| e.to_string()),
            DimseClientAssociation::Tls(a) => a.abort().map_err(|e| e.to_string()),
        }
    }
}

/// Build a `ClientAssociationOptions` pre-loaded with the calling AE title and,
/// when configured, the JWT token for User Identity Negotiation (PS3.7 D.3.3.7 type 5).
pub(super) fn base_assoc_opts(config: &DimseConfig) -> ClientAssociationOptions<'_> {
    let opts = ClientAssociationOptions::new().calling_ae_title(config.calling_ae_title.as_str());
    match config.jwt_token.as_deref().filter(|t| !t.is_empty()) {
        Some(token) => opts.jwt(token),
        None => opts,
    }
}

/// Apply a read timeout to `ClientAssociationOptions` only when `secs > 0`.
/// Passing `Duration::ZERO` to `read_timeout` maps to
/// `TcpStream::set_read_timeout(Some(Duration::ZERO))`, which the OS rejects.
pub(super) fn with_read_timeout(
    opts: ClientAssociationOptions,
    secs: u64,
) -> ClientAssociationOptions {
    if secs > 0 {
        opts.read_timeout(Duration::from_secs(secs))
    } else {
        opts
    }
}

pub(super) fn is_dimse_tls_enabled(config: &DimseConfig) -> bool {
    config.use_tls || config.address.starts_with("dimses://")
}

pub(super) fn dimse_server_name(config: &DimseConfig, connect_address: &str) -> Option<String> {
    config
        .tls_server_name
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_owned())
        .or_else(|| {
            connect_address
                .split_once('@')
                .map(|(_, host_port)| host_port)
                .and_then(|host_port| {
                    host_port
                        .rsplit_once(':')
                        .map(|(h, _)| h)
                        .or(Some(host_port))
                })
                .map(|host| host.trim_matches(['[', ']']))
                .filter(|host| !host.is_empty())
                .map(|host| host.to_owned())
        })
}

/// Whether an association-establish failure is worth retrying (PS3.8 §9.3.4:
/// A-ASSOCIATE-RJ result 2 rejected-transient, or TCP-level congestion signs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EstablishClass {
    Transient,
    Permanent,
}

/// Establish failure carrying its retryability classification. Converts into a
/// plain [`BackendError`] via `?` for callers that don't reschedule.
pub(super) struct EstablishError {
    pub class: EstablishClass,
    /// The peer answered with an A-ASSOCIATE-RJ, as opposed to the connection
    /// itself failing. Lets a retry tell "busy" from "not there".
    pub peer_rejected: bool,
    /// The peer accepted the association but none of the proposed
    /// presentation contexts: it does not serve the abstract syntax asked for.
    pub no_presentation_context: bool,
    pub error: BackendError,
}

impl From<EstablishError> for BackendError {
    fn from(e: EstablishError) -> Self {
        e.error
    }
}

/// Classify a dicom-ul establish error: an A-ASSOCIATE-RJ with result
/// rejected-transient (temporary congestion / local limit exceeded) and
/// connect-phase TCP refusals/resets/timeouts are transient — the target may
/// simply be out of association slots right now. Everything else is permanent.
fn classify_establish_error(e: &dicom_ul::association::Error) -> EstablishClass {
    use dicom_ul::association::Error as UlError;
    match e {
        UlError::Rejected { association_rj, .. } => classify_rejection(association_rj),
        UlError::Connect { source, .. } => classify_connect_io(source.kind()),
        _ => EstablishClass::Permanent,
    }
}

fn classify_rejection(rj: &dicom_ul::pdu::AssociationRJ) -> EstablishClass {
    if rj.result == dicom_ul::pdu::AssociationRJResult::Transient {
        EstablishClass::Transient
    } else {
        EstablishClass::Permanent
    }
}

fn classify_connect_io(kind: std::io::ErrorKind) -> EstablishClass {
    match kind {
        std::io::ErrorKind::ConnectionRefused
        | std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::ConnectionAborted
        | std::io::ErrorKind::TimedOut
        | std::io::ErrorKind::WouldBlock => EstablishClass::Transient,
        _ => EstablishClass::Permanent,
    }
}

/// Whether the peer answered with an A-ASSOCIATE-RJ, as opposed to the
/// connection itself failing.
fn is_peer_rejection(e: &dicom_ul::association::Error) -> bool {
    matches!(e, dicom_ul::association::Error::Rejected { .. })
}

fn is_no_presentation_context(e: &dicom_ul::association::Error) -> bool {
    matches!(
        e,
        dicom_ul::association::Error::NoAcceptedPresentationContexts { .. }
    )
}

pub(super) fn establish_dimse_assoc(
    opts: ClientAssociationOptions,
    config: &DimseConfig,
    operation: &str,
) -> Result<DimseClientAssociation, EstablishError> {
    establish_dimse_assoc_for(opts, config, operation, None)
}

/// Pauses before re-trying an association the peer rejected as transient. Kept
/// short: the usual cause is the peer's association limit for this client still
/// counting an association this client has just released, which clears within
/// milliseconds.
const REJECTED_ESTABLISH_RETRY_MS: &[u64] = &[10, 50, 200];

/// [`establish_dimse_assoc`] for an operation whose failure would otherwise be
/// final — one image of a C-GET batch has nothing that reschedules it. A
/// transient A-ASSOCIATE-RJ is retried after each pause in
/// [`REJECTED_ESTABLISH_RETRY_MS`]. The caller keeps its association permit
/// meanwhile, so the slot is not handed to another operation that would be
/// rejected the same way.
///
/// Only a rejection the peer actually sent is retried. A connect timeout is
/// classed transient too, but retrying it would multiply the connection timeout
/// for every image when the archive is simply down.
pub(super) fn establish_dimse_assoc_retrying(
    opts: ClientAssociationOptions,
    config: &DimseConfig,
    operation: &str,
) -> Result<DimseClientAssociation, BackendError> {
    retry_rejected(
        REJECTED_ESTABLISH_RETRY_MS,
        operation,
        || establish_dimse_assoc(opts.clone(), config, operation),
        std::thread::sleep,
    )
}

/// The loop behind [`establish_dimse_assoc_retrying`], with the attempt and the
/// pause passed in so it can be tested without a peer.
fn retry_rejected<T>(
    pauses_ms: &[u64],
    operation: &str,
    mut attempt: impl FnMut() -> Result<T, EstablishError>,
    mut pause: impl FnMut(Duration),
) -> Result<T, BackendError> {
    let mut pauses = pauses_ms.iter();
    let mut retries = 0usize;
    loop {
        match attempt() {
            Ok(value) => {
                if retries > 0 {
                    info!("{operation}: association accepted after {retries} retry(ies)");
                }
                return Ok(value);
            }
            Err(e) if e.peer_rejected && e.class == EstablishClass::Transient => {
                let Some(&ms) = pauses.next() else {
                    error!(
                        "{operation}: association still rejected after {retries} retry(ies), giving up"
                    );
                    return Err(e.error);
                };
                retries += 1;
                pause(Duration::from_millis(ms));
            }
            Err(e) => return Err(e.error),
        }
    }
}

/// Like [`establish_dimse_assoc`], but told the sole abstract syntax the caller
/// proposed, so a rejection can be explained (see [`dimse_abstract_syntax_hint`]).
pub(super) fn establish_dimse_assoc_for(
    opts: ClientAssociationOptions,
    config: &DimseConfig,
    operation: &str,
    abstract_syntax: Option<&str>,
) -> Result<DimseClientAssociation, EstablishError> {
    let syntax_hint = |error: &str| {
        abstract_syntax.map_or_else(String::new, |a| dimse_abstract_syntax_hint(error, a))
    };
    let permanent = |error: BackendError| EstablishError {
        class: EstablishClass::Permanent,
        peer_rejected: false,
        no_presentation_context: false,
        error,
    };
    let connect_address = normalize_dimse_connect_address(&config.address);
    if is_dimse_tls_enabled(config) {
        let server_name = dimse_server_name(config, &connect_address).ok_or_else(|| {
            error!("{operation}: missing TLS server name for {connect_address}");
            permanent(BackendError(format!(
                "{operation}: missing TLS server name"
            )))
        })?;
        debug!(
            "{operation}: establishing TLS association to {connect_address} (server_name={server_name})"
        );
        // A bad certificate path or unparsable key will not fix itself on a
        // retry, so identity failures are always permanent.
        let identity = match dimse_client_identity(config) {
            Ok(id) => id,
            Err(e) => {
                error!("{operation}: load client certificate failed: {e}");
                return Err(permanent(BackendError(format!(
                    "{operation}: client certificate: {e}"
                ))));
            }
        };
        let has_identity = identity.is_some();
        let tls_config = tls::build_rustls_client_config(identity).map_err(|e| {
            error!("{operation}: build TLS config failed: {e}");
            permanent(BackendError(format!("{operation}: build TLS config: {e}")))
        })?;
        let assoc = opts
            .tls_config(tls_config)
            .server_name(&server_name)
            .establish_with_tls(&connect_address)
            .map_err(|e| {
                let text = e.to_string();
                let hint = format!(
                    "{}{}",
                    dimse_client_cert_hint(&text, has_identity),
                    syntax_hint(&text)
                );
                error!(
                    "{operation}: TLS association to {connect_address} (server_name={server_name}) failed: {e}{hint}"
                );
                audit_node_authentication_failure(&connect_address, &text);
                EstablishError {
                    class: classify_establish_error(&e),
                    peer_rejected: is_peer_rejection(&e),
                    no_presentation_context: is_no_presentation_context(&e),
                    error: BackendError(format!("{operation} association failed: {e}{hint}")),
                }
            })?;
        debug!("{operation}: TLS association established to {connect_address}");
        Ok(DimseClientAssociation::Tls(Box::new(assoc)))
    } else {
        debug!("{operation}: establishing plain DIMSE association to {connect_address}");
        let assoc = opts.establish_with(&connect_address).map_err(|e| {
            let text = e.to_string();
            let hint = format!("{}{}", dimse_tls_mismatch_hint(&text), syntax_hint(&text));
            error!("{operation}: plain association to {connect_address} failed: {e}{hint}");
            EstablishError {
                class: classify_establish_error(&e),
                peer_rejected: is_peer_rejection(&e),
                no_presentation_context: is_no_presentation_context(&e),
                error: BackendError(format!("{operation} association failed: {e}{hint}")),
            }
        })?;
        debug!("{operation}: plain association established to {connect_address}");
        Ok(DimseClientAssociation::Plain(assoc))
    }
}

/// A TLS association that failed on a certificate — the peer's, or ours as
/// the peer judged it — is a Node Authentication alert (plan-70 §5). Other
/// failures (refused, timed out, rejected association) are not.
fn audit_node_authentication_failure(peer: &str, error: &str) {
    if !(tls::looks_like_certificate_error(error) || tls::looks_like_client_cert_required(error)) {
        return;
    }
    use crate::audit::{AlertKind, AlertSubject, AuditEvent, Outcome};
    crate::audit::emit(AuditEvent::security_alert(
        AlertKind::NodeAuthentication,
        Outcome::SeriousFailure,
        AlertSubject::Node(peer.to_owned()),
        format!("DIMSE TLS association failed: {error}"),
    ));
}

/// Load the configured mutual-TLS client identity, if any. `Ok(None)` means no
/// client certificate is configured — the server may still be happy with a
/// server-authenticated-only handshake.
fn dimse_client_identity(config: &DimseConfig) -> Result<Option<tls::ClientIdentity>, String> {
    let Some(cert) = config
        .tls_client_cert
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let key = config
        .tls_client_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    tls::load_client_identity(cert, key).map(Some)
}

/// Returns a hint when a TLS handshake fails in a way that suggests a client
/// certificate problem. The same alerts mean different things depending on
/// whether we sent one: missing certificate, or one the server would not accept.
pub(super) fn dimse_client_cert_hint(error: &str, has_identity: bool) -> &'static str {
    if !tls::looks_like_client_cert_required(error) {
        return "";
    }
    if has_identity {
        " — the server rejected the client certificate (check that it is trusted by the server's CA and not expired)"
    } else {
        " — server may require a client certificate (mutual TLS); configure one in connection settings"
    }
}

/// Returns a hint when an association was *rejected* and the only abstract
/// syntax we proposed is one the peer plausibly does not know: a vendor-private
/// SOP class (any UID outside the DICOM Standard's `1.2.840.10008` root), or an
/// empty one because the source index never recorded a SOP Class UID.
///
/// PS3.8 §7.1.1.13 lets an SCP that finds no acceptable presentation context
/// reject the whole association instead of rejecting just the context, and the
/// A-ASSOCIATE-RJ reason is typically the useless "no reason given" — leaving
/// an error that looks like a connectivity or credentials problem when it is
/// really an unsupported SOP class.
pub(super) fn dimse_abstract_syntax_hint(error: &str, abstract_syntax: &str) -> String {
    if !error.to_ascii_lowercase().contains("rejected") {
        return String::new();
    }
    let abstract_syntax = abstract_syntax.trim();
    if abstract_syntax.is_empty() {
        return " — no SOP Class UID is recorded for these instances, so no usable presentation \
                context could be proposed"
            .to_owned();
    }
    if abstract_syntax.starts_with(DICOM_STANDARD_UID_ROOT) {
        return String::new();
    }
    let vendor = match resolve_uid_manufacturer(abstract_syntax) {
        Some(name) => format!("{name}-private"),
        None => "private".to_owned(),
    };
    format!(
        " — the target may not accept SOP class {abstract_syntax} ({vendor}); add it to the \
         archive's supported storage SOP classes"
    )
}

/// Returns a hint when a plain DIMSE connection receives what looks like TLS bytes.
/// "Incoming pdu was too large" is the DICOM PDU parser's reaction to a TLS ServerHello.
pub(super) fn dimse_tls_mismatch_hint(error: &str) -> &'static str {
    if error.to_ascii_lowercase().contains("too large") {
        " — server may require TLS (enable 'Use TLS' in connection settings)"
    } else {
        ""
    }
}

pub(super) fn normalize_dimse_connect_address(addr: &str) -> String {
    let addr = addr
        .strip_prefix("dimse://")
        .or_else(|| addr.strip_prefix("dimses://"))
        .unwrap_or(addr);

    let Some((aet, host_port)) = addr.split_once('@') else {
        return addr.to_owned();
    };

    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };

    if host.eq_ignore_ascii_case("localhost") {
        match port {
            Some(p) if !p.is_empty() => format!("{aet}@127.0.0.1:{p}"),
            _ => format!("{aet}@127.0.0.1"),
        }
    } else {
        addr.to_owned()
    }
}

/// If an AE title follows the `RET<number>` convention (e.g. `RET1234`),
/// return the embedded number as the implied C-MOVE listener port.
/// Returns `None` for any other AE title.
pub(super) fn aet_implied_port(aet: &str) -> Option<u16> {
    let digits = aet.trim().strip_prefix("RET")?;
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u16>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_ul::pdu::{
        AssociationRJ, AssociationRJResult, AssociationRJServiceProviderPresentationReason,
        AssociationRJServiceUserReason, AssociationRJSource,
    };

    fn establish_err(class: EstablishClass, peer_rejected: bool) -> EstablishError {
        EstablishError {
            class,
            peer_rejected,
            no_presentation_context: false,
            error: BackendError("association rejected".to_owned()),
        }
    }

    /// The observed case: the peer's per-client limit still counts an
    /// association just released, so the next one is briefly refused.
    #[test]
    fn a_transient_rejection_is_retried_until_the_peer_accepts() {
        let mut outcomes = vec![
            Err(establish_err(EstablishClass::Transient, true)),
            Err(establish_err(EstablishClass::Transient, true)),
            Ok(7),
        ]
        .into_iter();
        let mut pauses = Vec::new();
        let got = retry_rejected(
            &[10, 50, 200],
            "test",
            || outcomes.next().expect("no more attempts expected"),
            |d| pauses.push(d),
        );
        assert_eq!(got.ok(), Some(7));
        assert_eq!(
            pauses,
            [Duration::from_millis(10), Duration::from_millis(50)]
        );
    }

    #[test]
    fn retrying_gives_up_when_the_pauses_run_out() {
        let mut attempts = 0;
        let got: Result<(), _> = retry_rejected(
            &[10, 50],
            "test",
            || {
                attempts += 1;
                Err(establish_err(EstablishClass::Transient, true))
            },
            |_| {},
        );
        assert!(got.is_err());
        assert_eq!(attempts, 3, "one attempt plus one per pause");
    }

    /// A permanent rejection will not change, and a connection that failed
    /// outright (timeout, refusal) says nothing about a busy peer — retrying it
    /// would only multiply the connect timeout.
    #[test]
    fn only_a_transient_rejection_from_the_peer_is_retried() {
        for (class, peer_rejected) in [
            (EstablishClass::Permanent, true),
            (EstablishClass::Transient, false),
        ] {
            let mut attempts = 0;
            let got: Result<(), _> = retry_rejected(
                &[10, 50, 200],
                "test",
                || {
                    attempts += 1;
                    Err(establish_err(class, peer_rejected))
                },
                |_| {},
            );
            assert!(got.is_err());
            assert_eq!(attempts, 1, "{class:?}, peer_rejected={peer_rejected}");
        }
    }

    #[test]
    fn transient_rejection_is_retryable() {
        // PS3.8 §9.3.4: rejected-transient / temporary-congestion — the SCP is
        // momentarily out of association slots; the shard must be rescheduled.
        let rj = AssociationRJ {
            result: AssociationRJResult::Transient,
            source: AssociationRJSource::ServiceProviderPresentation(
                AssociationRJServiceProviderPresentationReason::TemporaryCongestion,
            ),
        };
        assert_eq!(classify_rejection(&rj), EstablishClass::Transient);
    }

    #[test]
    fn permanent_rejection_is_not_retryable() {
        let rj = AssociationRJ {
            result: AssociationRJResult::Permanent,
            source: AssociationRJSource::ServiceUser(
                AssociationRJServiceUserReason::CalledAETitleNotRecognized,
            ),
        };
        assert_eq!(classify_rejection(&rj), EstablishClass::Permanent);
    }

    #[test]
    fn missing_client_cert_is_hinted_at() {
        // rustls renders the peer's fatal alert like this; TLS 1.3 servers send
        // CertificateRequired, TLS 1.2 servers HandshakeFailure.
        for alert in [
            "received fatal alert: CertificateRequired",
            "received fatal alert: HandshakeFailure",
            "received fatal alert: BadCertificate",
        ] {
            assert!(
                dimse_client_cert_hint(alert, false).contains("may require a client certificate"),
                "no hint for {alert}"
            );
        }
    }

    #[test]
    fn configured_client_cert_changes_the_hint() {
        let hint = dimse_client_cert_hint("received fatal alert: CertificateRequired", true);
        assert!(hint.contains("rejected the client certificate"), "{hint}");
    }

    #[test]
    fn unrelated_tls_errors_get_no_client_cert_hint() {
        for error in [
            "invalid peer certificate: UnknownIssuer",
            "connection refused",
        ] {
            assert!(dimse_client_cert_hint(error, false).is_empty(), "{error}");
            assert!(dimse_client_cert_hint(error, true).is_empty(), "{error}");
        }
    }

    #[test]
    fn client_identity_is_only_loaded_when_configured() {
        let mut config = DimseConfig::new("AET@host:104");
        assert!(dimse_client_identity(&config).expect("no cert").is_none());

        // The UI writes an empty string rather than dropping the field.
        config.tls_client_cert = Some("   ".to_owned());
        assert!(
            dimse_client_identity(&config)
                .expect("blank cert")
                .is_none()
        );

        config.tls_client_cert = Some("/nonexistent/client.pem".to_owned());
        assert!(dimse_client_identity(&config).is_err());
    }

    #[test]
    fn private_sop_class_explains_a_rejection() {
        // A Varian-private storage SOP class: the SCP has no matching abstract
        // syntax and rejects the whole association with the least informative
        // reason code there is.
        let hint = dimse_abstract_syntax_hint(
            "association rejected no reason given",
            "1.2.246.352.70.1.70",
        );
        assert!(hint.contains("1.2.246.352.70.1.70"), "{hint}");
        assert!(hint.contains("Varian-private"), "{hint}");
    }

    #[test]
    fn unknown_root_is_still_flagged_as_private() {
        let hint =
            dimse_abstract_syntax_hint("association rejected no reason given", "1.3.9.9.9.1.2.3");
        assert!(hint.contains("(private)"), "{hint}");
    }

    #[test]
    fn missing_sop_class_is_named_as_the_cause() {
        let hint = dimse_abstract_syntax_hint("association rejected no reason given", "  ");
        assert!(hint.contains("No SOP Class UID is recorded") || hint.contains("no SOP Class UID"));
    }

    #[test]
    fn standard_sop_classes_and_non_rejections_get_no_hint() {
        // RT Plan Storage — a rejection here means something else entirely.
        assert!(
            dimse_abstract_syntax_hint(
                "association rejected no reason given",
                "1.2.840.10008.5.1.4.1.1.481.5"
            )
            .is_empty()
        );
        // Not a rejection: the SOP class is irrelevant to a connect failure.
        assert!(dimse_abstract_syntax_hint("connection refused", "1.2.246.352.70.1.70").is_empty());
    }

    #[test]
    fn connect_errors_classify_by_kind() {
        assert_eq!(
            classify_connect_io(std::io::ErrorKind::ConnectionRefused),
            EstablishClass::Transient
        );
        assert_eq!(
            classify_connect_io(std::io::ErrorKind::TimedOut),
            EstablishClass::Transient
        );
        assert_eq!(
            classify_connect_io(std::io::ErrorKind::PermissionDenied),
            EstablishClass::Permanent
        );
    }
}
