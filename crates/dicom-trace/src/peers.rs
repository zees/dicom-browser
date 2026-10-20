//! Known peers: the configured connections an association or HTTP
//! connection can be tagged with (plan-65 §7, "connection-name tags").

use std::net::IpAddr;

use crate::model::Protocol;
use crate::store::Connection;

/// A DICOM application entity or DICOMweb server the user has configured
/// somewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownPeer {
    /// Shown as the tag.
    pub name: String,
    pub protocol: Protocol,
    /// Empty for DICOMweb.
    pub ae_title: String,
    /// Host name or IP literal; empty matches any host.
    pub host: String,
    pub port: u16,
}

impl KnownPeer {
    /// Whether `conn`'s acceptor is this peer: the port must match; the
    /// called AE title too, when it was captured. The host is compared when
    /// it is an IP literal or `localhost`; a host name is not resolved
    /// (that would need DNS on the UI thread), so it then rests on AE title
    /// and port. Without a captured AE title the host must match exactly.
    pub fn matches(&self, conn: &Connection) -> bool {
        let server = conn.meta.server;
        if server.port() != self.port || conn.meta.protocol != self.protocol {
            return false;
        }
        let host = self
            .host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']');
        let ip = canonical(server.ip());
        let host_match = if host.is_empty() {
            None
        } else if host.eq_ignore_ascii_case("localhost") {
            Some(ip.is_loopback())
        } else {
            host.parse::<IpAddr>().ok().map(|h| canonical(h) == ip)
        };
        match conn.association().and_then(|a| a.called_ae.as_deref()) {
            Some(called) => called.trim() == self.ae_title.trim() && host_match != Some(false),
            None => host_match == Some(true),
        }
    }
}

/// The first configured peer `conn`'s acceptor matches.
pub fn peer_name<'a>(peers: &'a [KnownPeer], conn: &Connection) -> Option<&'a str> {
    peers
        .iter()
        .find(|p| p.matches(conn))
        .map(|p| p.name.as_str())
}

/// IPv4-mapped IPv6 addresses compare as IPv4.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}
