use super::BackendError;
use crate::backend::tls;
use crate::config::DimseConfig;
use dicom_ul::association::client::{ClientAssociation, ClientAssociationOptions, TlsStream};
use dicom_ul::pdu::{Pdu, PresentationContextNegotiated};
use log::{debug, error};
use std::time::Duration;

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

pub(super) fn establish_dimse_assoc(
    opts: ClientAssociationOptions,
    config: &DimseConfig,
    operation: &str,
) -> Result<DimseClientAssociation, BackendError> {
    let connect_address = normalize_dimse_connect_address(&config.address);
    if is_dimse_tls_enabled(config) {
        let server_name = dimse_server_name(config, &connect_address).ok_or_else(|| {
            error!("{operation}: missing TLS server name for {connect_address}");
            BackendError(format!("{operation}: missing TLS server name"))
        })?;
        debug!(
            "{operation}: establishing TLS association to {connect_address} (server_name={server_name})"
        );
        let tls_config = tls::build_rustls_client_config().map_err(|e| {
            error!("{operation}: build TLS config failed: {e}");
            BackendError(format!("{operation}: build TLS config: {e}"))
        })?;
        let assoc = opts
            .tls_config(tls_config)
            .server_name(&server_name)
            .establish_with_tls(&connect_address)
            .map_err(|e| {
                error!(
                    "{operation}: TLS association to {connect_address} (server_name={server_name}) failed: {e}"
                );
                BackendError(format!("{operation} association failed: {e}"))
            })?;
        debug!("{operation}: TLS association established to {connect_address}");
        Ok(DimseClientAssociation::Tls(Box::new(assoc)))
    } else {
        debug!("{operation}: establishing plain DIMSE association to {connect_address}");
        let assoc = opts.establish_with(&connect_address).map_err(|e| {
            let hint = dimse_tls_mismatch_hint(&e.to_string());
            error!("{operation}: plain association to {connect_address} failed: {e}{hint}");
            BackendError(format!("{operation} association failed: {e}{hint}"))
        })?;
        debug!("{operation}: plain association established to {connect_address}");
        Ok(DimseClientAssociation::Plain(assoc))
    }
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
