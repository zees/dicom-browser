//! The links to the Audit Record Repository (syslog over TLS or UDP) or to an
//! OTLP collector, and the thread that drains the queue over them (plan-70 §1
//! `sender.rs`, decision 11).

use std::io::Write as _;
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use log::{debug, info, warn};
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};

use super::{LinkState, Shared, syslog};
use crate::backend::tls;
use crate::config::{AtnaSettings, AuditTransport};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const BATCH: usize = 50;
/// Messages per OTLP request (plan-70 decision 11).
const OTLP_BATCH: usize = 100;
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Larger UDP datagrams risk truncation (ITI TF-2 §3.20.4.1.2.1.2: the ARR
/// "may truncate messages longer than 1024 bytes or the MTU size").
const UDP_COMFORT_BYTES: usize = 1024;
/// How long to listen for a late handshake rejection (see `Link::connect`).
const HANDSHAKE_SETTLE: Duration = Duration::from_millis(400);
/// How long to listen for a close or alert after a batch, before the batch
/// is acknowledged.
const BATCH_SETTLE: Duration = Duration::from_millis(100);

/// An open link to the repository.
pub(super) enum Link {
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
    Udp(UdpSocket),
    /// OTLP is request/response: nothing stays open, this is the checked
    /// configuration and its HTTP client.
    #[cfg(feature = "otlp")]
    Otlp(super::otlp::Exporter),
}

impl Link {
    /// Open a link as `settings` describe. A TLS link has completed its
    /// handshake when this returns, so certificate problems surface here; an
    /// OTLP one has only been checked, and fails at its first request.
    pub(super) fn connect(settings: &AtnaSettings, shared: &Shared) -> Result<Self, String> {
        let syslog_address = || {
            settings
                .arr_address()
                .ok_or("no Audit Record Repository is configured")
        };
        match settings.transport {
            AuditTransport::Tls => {
                let (host, port) = syslog_address()?;
                let identity = match settings.client_cert() {
                    Some(cert) => Some(
                        tls::load_client_identity(cert, settings.client_key())
                            .map_err(|e| format!("client certificate: {e}"))?,
                    ),
                    None => None,
                };
                let config = (shared.tls_config)(identity)?;
                let name = ServerName::try_from(host.to_owned())
                    .map_err(|e| format!("invalid TLS server name {host:?}: {e}"))?;
                let tcp = connect_tcp(host, port)?;
                let conn = ClientConnection::new(config, name)
                    .map_err(|e| format!("TLS setup for {host}:{port}: {e}"))?;
                let mut stream = StreamOwned::new(conn, tcp);
                while stream.conn.is_handshaking() {
                    stream
                        .conn
                        .complete_io(&mut stream.sock)
                        .map_err(|e| format!("TLS handshake with {host}:{port}: {e}"))?;
                }
                let mut link = Self::Tls(Box::new(stream));
                // In TLS 1.3 the server judges our certificate after our side
                // of the handshake is done: a rejection arrives as an alert
                // we only see by reading.
                link.check_alive(HANDSHAKE_SETTLE)
                    .map_err(|e| format!("TLS handshake with {host}:{port}: {e}"))?;
                Ok(link)
            }
            AuditTransport::Udp => {
                let (host, port) = syslog_address()?;
                let addr = (host, port)
                    .to_socket_addrs()
                    .map_err(|e| format!("cannot resolve {host}: {e}"))?
                    .next()
                    .ok_or_else(|| format!("{host} has no address"))?;
                let local = if addr.is_ipv4() {
                    "0.0.0.0:0"
                } else {
                    "[::]:0"
                };
                let socket = UdpSocket::bind(local).map_err(|e| format!("UDP socket: {e}"))?;
                socket
                    .connect(addr)
                    .map_err(|e| format!("UDP to {addr}: {e}"))?;
                Ok(Self::Udp(socket))
            }
            #[cfg(feature = "otlp")]
            AuditTransport::Otlp => Ok(Self::Otlp(super::otlp::Exporter::new(
                settings,
                shared.otlp_loopback_http,
            )?)),
            #[cfg(not(feature = "otlp"))]
            AuditTransport::Otlp => {
                Err("this build has no OTLP support (cargo feature \"otlp\")".to_owned())
            }
        }
    }

    /// Send one RFC 5424 message. Over TLS a successful write means the bytes
    /// were handed to the connection: RFC 5425 has no acknowledgement, so a
    /// message written just before the peer drops the connection can be lost.
    pub(super) fn send(&mut self, message: &[u8]) -> Result<(), String> {
        match self {
            Self::Tls(stream) => stream
                .write_all(&syslog::octet_counted(message))
                .and_then(|()| stream.flush())
                .map_err(|e| format!("write: {e}")),
            Self::Udp(socket) => {
                if message.len() > UDP_COMFORT_BYTES {
                    debug!(
                        "[AUDIT] {}-byte message over UDP may be truncated by the repository",
                        message.len()
                    );
                }
                socket
                    .send(message)
                    .map(|_| ())
                    .map_err(|e| format!("send: {e}"))
            }
            #[cfg(feature = "otlp")]
            Self::Otlp(_) => Err("an OTLP link sends whole batches".to_owned()),
        }
    }

    /// Whether the peer has closed the link or sent an alert, waiting up to
    /// `wait` for one. Syslog peers never send application data, so anything
    /// that arrives is either TLS housekeeping (session tickets, handled by
    /// rustls) or bad news. A no-op for UDP.
    pub(super) fn check_alive(&mut self, wait: Duration) -> Result<(), String> {
        let Self::Tls(stream) = self else {
            return Ok(());
        };
        let _ = stream.sock.set_read_timeout(Some(wait));
        let mut buf = [0u8; 256];
        let result = match std::io::Read::read(stream.as_mut(), &mut buf) {
            Ok(0) => Err("the repository closed the connection".to_owned()),
            Ok(_) => Ok(()),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        };
        let _ = stream.sock.set_read_timeout(Some(IO_TIMEOUT));
        result
    }

    pub(super) fn describe(&self) -> String {
        match self {
            Self::Tls(stream) => {
                let version = stream
                    .conn
                    .protocol_version()
                    .map(|v| format!("{v:?}"))
                    .unwrap_or_else(|| "TLS".to_owned());
                format!("{version}, mutual authentication as configured")
            }
            Self::Udp(_) => "UDP, unprotected".to_owned(),
            #[cfg(feature = "otlp")]
            Self::Otlp(exporter) => exporter.describe(),
        }
    }
}

fn connect_tcp(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {host}: {e}"))?;
    let mut last = format!("{host} has no address");
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(tcp) => {
                let _ = tcp.set_write_timeout(Some(IO_TIMEOUT));
                let _ = tcp.set_read_timeout(Some(IO_TIMEOUT));
                let _ = tcp.set_nodelay(true);
                return Ok(tcp);
            }
            Err(e) => last = format!("connect to {addr}: {e}"),
        }
    }
    Err(last)
}

/// The sender thread: drains the queue to the repository until shut down.
pub(super) fn run(shared: Arc<Shared>, done: std::sync::mpsc::Sender<()>) {
    let mut link: Option<Link> = None;
    let mut link_generation = 0;
    let mut backoff = Duration::from_secs(1);
    let mut last_error = String::new();

    loop {
        let deadline = shared.stop_deadline();
        if deadline.is_some_and(|d| Instant::now() >= d) {
            break;
        }
        let generation = shared.generation();
        if generation != link_generation {
            // The settings changed: reconnect with the new ones.
            link = None;
            link_generation = generation;
            backoff = Duration::from_secs(1);
        }
        let settings = shared.settings();
        let Some(queue) = shared.queue_if_open() else {
            shared.set_link(LinkState::Idle);
            if deadline.is_some() {
                break;
            }
            shared.wait(None);
            continue;
        };
        shared.refresh_counts(&queue);

        let batch_size = if settings.transport == AuditTransport::Otlp {
            OTLP_BATCH
        } else {
            BATCH
        };
        let batch = match queue.peek(batch_size) {
            Ok(b) => b,
            Err(e) => {
                warn!("[AUDIT] cannot read the audit queue: {e}");
                shared.wait(Some(backoff));
                continue;
            }
        };
        if batch.is_empty() {
            if deadline.is_some() {
                break;
            }
            if link.is_none() {
                shared.set_link(LinkState::Idle);
            }
            shared.wait(None);
            continue;
        }
        if !settings.destination_configured() {
            shared.set_link(LinkState::NotConfigured);
            if deadline.is_some() {
                break;
            }
            shared.wait(None);
            continue;
        }

        if link.is_none() {
            match Link::connect(&settings, &shared) {
                Ok(l) => {
                    info!(
                        "[AUDIT] connected to the audit repository ({})",
                        l.describe()
                    );
                    link = Some(l);
                    backoff = Duration::from_secs(1);
                    last_error.clear();
                    shared.set_link(LinkState::Connected);
                }
                Err(e) => {
                    if e != last_error {
                        warn!("[AUDIT] audit repository unreachable: {e}");
                        last_error = e.clone();
                    }
                    shared.set_link(LinkState::Failing(e));
                    if deadline.is_some() {
                        break;
                    }
                    shared.wait(Some(backoff));
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    continue;
                }
            }
        }

        let header = shared.syslog_header(&settings);
        let mut sent = Vec::with_capacity(batch.len());
        let failure = match link.as_mut() {
            #[cfg(feature = "otlp")]
            Some(Link::Otlp(exporter)) => {
                let ctx = super::otlp::Context {
                    source_id: shared.context(&settings).source_id,
                    header,
                };
                // All or nothing: a refused batch stays queued and goes again.
                match exporter.export(&batch, &ctx) {
                    Ok(()) => {
                        sent.extend(batch.iter().map(|m| m.id));
                        None
                    }
                    Err(e) => Some(format!("audit collector did not take the batch: {e}")),
                }
            }
            Some(l) => batch.iter().find_map(|m| {
                let bytes = syslog::message(&header, &m.xml, m.created, m.outcome);
                match l.send(&bytes) {
                    Ok(()) => {
                        sent.push(m.id);
                        None
                    }
                    Err(e) => Some(format!("audit repository link failed: {e}")),
                }
            }),
            None => None,
        };
        if let Some(e) = failure {
            warn!("[AUDIT] {e}");
            shared.set_link(LinkState::Failing(e));
            link = None;
        }
        // A peer that closed on us while we wrote: the batch is not taken as
        // delivered, it is sent again on the next link.
        if let Some(l) = link.as_mut()
            && let Err(e) = l.check_alive(BATCH_SETTLE)
        {
            warn!("[AUDIT] audit repository link failed after sending: {e}");
            shared.set_link(LinkState::Failing(e));
            link = None;
            sent.clear();
        }
        if let Err(e) = queue.ack(&sent) {
            // Not deleted: the messages are sent again, which an ARR
            // tolerates better than losing them.
            warn!("[AUDIT] cannot remove sent messages from the queue: {e}");
        }
        if link.is_some() && !sent.is_empty() {
            shared.report_overflow(&queue);
        }
        shared.refresh_counts(&queue);
        if link.is_none() {
            // A write failed: back off as for a failed connect, so a peer
            // that accepts and then drops us is not hammered.
            if deadline.is_some() {
                break;
            }
            shared.wait(Some(backoff));
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }
    let _ = done.send(());
}
