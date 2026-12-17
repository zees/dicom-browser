use serde::{Deserialize, Serialize};

use super::enums::{
    ArchiveCacheMode, InstanceEncoding, RetrieveMethod, RetrieveMode, RtMetadataQuery, StoreLayout,
    WatchMode,
};

// ---------------------------------------------------------------------------
// DicomConnection trait
// ---------------------------------------------------------------------------

pub trait DicomConnection {
    fn name(&self) -> Option<&str>;
    fn address(&self) -> &str;

    fn display_label(&self) -> String {
        match self.name() {
            Some(n) if !n.is_empty() => format!("{} ({})", n, self.address()),
            _ => self.address().to_owned(),
        }
    }
}

/// Default for the per-connection "Query on Connect" flag: query immediately
/// after connecting. When `false`, connecting only verifies availability
/// (C-ECHO / probe) and the user is prompted to search for a patient.
fn default_query_on_connect() -> bool {
    true
}

fn default_change_poll_secs() -> u64 {
    DicomWebConfig::DEFAULT_CHANGE_POLL_SECS
}

// ---------------------------------------------------------------------------
// DICOMWeb connection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DicomWebConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub address: String,
    /// JWT token sent as `Authorization: Bearer <token>` on every HTTP request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jwt_token: Option<String>,
    /// Path to a PEM client certificate chain (leaf first) presented when the
    /// server requests one (mutual TLS). Only the path is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_cert: Option<String>,
    /// Path to the PEM private key for `tls_client_cert`. `None` means the key
    /// is in the certificate file (combined PEM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_key: Option<String>,
    /// Query the archive immediately after connecting. When `false`, connecting
    /// only checks availability and prompts the user to search.
    #[serde(default = "default_query_on_connect")]
    pub query_on_connect: bool,
    /// Search term (patient name or ID) pre-filled into the search field when
    /// a tab connects to this archive, so the first query is already
    /// filtered. `None` connects unfiltered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_query: Option<String>,
    /// A target the Send dialog delivers to, not an archive to browse (#163):
    /// kept out of the address bar and the connection pickers, offered only
    /// as a Direct-mode Send target.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub send_only: bool,
    /// Seconds between change-feed polls (plan-41). `0` disables polling.
    ///
    /// Only has an effect against a server that advertises the feed in its
    /// capabilities document; elsewhere nothing is ever requested.
    #[serde(default = "default_change_poll_secs")]
    pub change_poll_secs: u64,
    /// What this connection may remember about its archive between sessions
    /// (plan-46 §6.1). A missing field resolves to
    /// [`ArchiveCacheMode::RememberAndUpdate`], so connection files written
    /// before plan-46 gain the feature without being edited.
    #[serde(default)]
    pub archive_cache: ArchiveCacheMode,
    /// Keep retrieved instances of this archive in the local instance cache
    /// (plan-50). Opt-in; effective only while the global switch is on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub instance_cache: bool,
    /// How instances travel on retrieve and store (plan-49). Missing means
    /// Part-10, and Part-10 is not written back, so files predating the
    /// setting stay byte-for-byte unchanged.
    #[serde(default, skip_serializing_if = "InstanceEncoding::is_default")]
    pub instance_encoding: InstanceEncoding,
    /// Whether the RT bundle sweep may read RT reference metadata by query
    /// (plan-57). Missing means `auto`, and `auto` is not written back.
    #[serde(default, skip_serializing_if = "RtMetadataQuery::is_default")]
    pub rt_metadata_query: RtMetadataQuery,
}

impl DicomWebConfig {
    /// Default change-feed poll interval (plan-41).
    ///
    /// 30 s because the server answers a poll with one index seek, and the cost
    /// of being half a minute stale is a marker appearing slightly late.
    /// Polling faster multiplies load across every connected client for no real
    /// gain.
    pub const DEFAULT_CHANGE_POLL_SECS: u64 = 30;

    pub fn new(address: impl Into<String>) -> Self {
        Self {
            name: None,
            address: address.into(),
            jwt_token: None,
            tls_client_cert: None,
            tls_client_key: None,
            query_on_connect: default_query_on_connect(),
            default_query: None,
            send_only: false,
            change_poll_secs: default_change_poll_secs(),
            archive_cache: ArchiveCacheMode::default(),
            instance_cache: false,
            instance_encoding: InstanceEncoding::default(),
            rt_metadata_query: RtMetadataQuery::default(),
        }
    }
}

impl DicomConnection for DicomWebConfig {
    fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
    fn address(&self) -> &str {
        &self.address
    }
}

// ---------------------------------------------------------------------------
// FHIR connection
// ---------------------------------------------------------------------------

/// FHIR R4/R5 backend pointed at a FHIR base URL.
///
/// Queries use Patient and ImagingStudy resources; retrieval is delegated to a
/// DICOMweb endpoint discovered through `ImagingStudy.endpoint`. The credentials
/// — the JWT token sent as `Authorization: Bearer ...` and the mutual-TLS client
/// certificate — are used for both the FHIR endpoint and the discovered DICOMweb
/// endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FhirConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jwt_token: Option<String>,
    /// Path to a PEM client certificate chain (leaf first) presented when the
    /// server requests one (mutual TLS). Only the path is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_cert: Option<String>,
    /// Path to the PEM private key for `tls_client_cert`. `None` means the key
    /// is in the certificate file (combined PEM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_key: Option<String>,
    /// Query the archive immediately after connecting. When `false`, connecting
    /// only checks availability and prompts the user to search.
    #[serde(default = "default_query_on_connect")]
    pub query_on_connect: bool,
    /// Search term (patient name or ID) pre-filled into the search field when
    /// a tab connects to this archive, so the first query is already
    /// filtered. `None` connects unfiltered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_query: Option<String>,
    /// Base URL this server should use to reach *this* application's webhook for
    /// FHIR subscription notifications (scheme + host + port, e.g.
    /// `http://192.168.1.50:9090`). The `/webhook/fhir/{client_id}/{sub_id}` path
    /// is appended automatically. When empty, defaults to
    /// `http://localhost:{webhook_bind_port}`. Per-connection because network
    /// reachability of this client differs per server (LAN / NAT / proxy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_callback_url: Option<String>,
    /// What this connection may remember about its archive between sessions
    /// (plan-46 §6.1). A missing field resolves to
    /// [`ArchiveCacheMode::RememberAndUpdate`], so connection files written
    /// before plan-46 gain the feature without being edited.
    #[serde(default)]
    pub archive_cache: ArchiveCacheMode,
    /// Keep retrieved instances of this archive in the local instance cache
    /// (plan-50). Opt-in; effective only while the global switch is on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub instance_cache: bool,
}

impl FhirConfig {
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            name: None,
            address: address.into(),
            jwt_token: None,
            tls_client_cert: None,
            tls_client_key: None,
            query_on_connect: default_query_on_connect(),
            default_query: None,
            webhook_callback_url: None,
            archive_cache: ArchiveCacheMode::default(),
            instance_cache: false,
        }
    }
}

impl DicomConnection for FhirConfig {
    fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
    fn address(&self) -> &str {
        &self.address
    }
}

// ---------------------------------------------------------------------------
// FileSystem connection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileSystemConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub address: String,
    /// Scan the folder immediately after connecting. When `false`, connecting
    /// only checks the folder is reachable and prompts the user to search.
    #[serde(default = "default_query_on_connect")]
    pub query_on_connect: bool,
    /// Search term (patient name or ID) pre-filled into the search field when
    /// a tab connects to this archive, so the first query is already
    /// filtered. `None` connects unfiltered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_query: Option<String>,
    /// A target the Send dialog delivers to, not an archive to browse (#163):
    /// kept out of the address bar and the connection pickers, offered only
    /// as a Direct-mode Send target.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub send_only: bool,
    /// Folder layout used when *storing* into this connection. A missing field
    /// resolves to [`StoreLayout::PatientStudySeries`] — see its docs for why
    /// the default applies to pre-existing connections too.
    #[serde(default)]
    pub store_layout: StoreLayout,
    /// Whether to watch this folder for changes made outside the app while a
    /// tab has it open (plan-35).
    #[serde(default)]
    pub watch: WatchMode,
}

impl FileSystemConfig {
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            name: None,
            address: address.into(),
            query_on_connect: default_query_on_connect(),
            default_query: None,
            send_only: false,
            store_layout: StoreLayout::default(),
            watch: WatchMode::default(),
        }
    }
}

impl DicomConnection for FileSystemConfig {
    fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
    fn address(&self) -> &str {
        &self.address
    }
}

// ---------------------------------------------------------------------------
// DIMSE connection  (method settings + expert/low-level settings merged)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DimseConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub address: String,

    // --- Retrieval method ---
    #[serde(default)]
    pub retrieve_method: RetrieveMethod,
    #[serde(default)]
    pub retrieve_mode: RetrieveMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_aet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_port: Option<u16>,

    // --- Authentication ---
    /// JWT token sent in the User Identity Negotiation (PS3.7 Annex D.3.3.7, IdentityType 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jwt_token: Option<String>,

    // --- TLS ---
    #[serde(default)]
    pub use_tls: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_server_name: Option<String>,
    /// Path to a PEM client certificate chain (leaf first) presented for
    /// mutual TLS. Only the path is stored — never key material.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_cert: Option<String>,
    /// Path to the PEM private key for `tls_client_cert`. `None` means the key
    /// is in the certificate file (combined PEM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_key: Option<String>,

    // --- Behaviour ---
    /// Query the archive immediately after connecting. When `false`, connecting
    /// issues a C-ECHO and prompts the user to search for a patient.
    #[serde(default = "default_query_on_connect")]
    pub query_on_connect: bool,
    /// Search term (patient name or ID) pre-filled into the search field when
    /// a tab connects to this archive, so the first query is already
    /// filtered. `None` connects unfiltered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_query: Option<String>,
    /// A target the Send dialog delivers to, not an archive to browse (#163):
    /// kept out of the address bar and the connection pickers, offered only
    /// as a Direct-mode Send target.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub send_only: bool,
    /// What this connection may remember about its archive between sessions
    /// (plan-46 §6.1). A missing field resolves to
    /// [`ArchiveCacheMode::RememberAndUpdate`], so connection files written
    /// before plan-46 gain the feature without being edited.
    #[serde(default)]
    pub archive_cache: ArchiveCacheMode,
    /// Keep retrieved instances of this archive in the local instance cache
    /// (plan-50). Opt-in; effective only while the global switch is on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub instance_cache: bool,
    /// Whether the RT bundle sweep may read RT reference metadata by query
    /// (plan-57). Missing means `auto`, and `auto` is not written back.
    #[serde(default, skip_serializing_if = "RtMetadataQuery::is_default")]
    pub rt_metadata_query: RtMetadataQuery,

    // --- Expert settings ---
    pub calling_ae_title: String,
    pub connection_timeout_secs: u64,
    pub response_timeout_secs: u64,
    pub max_pdu_length: u32,
    /// PDU length for retrieval associations. Falls back to `max_pdu_length` when 0.
    #[serde(default)]
    pub transfer_pdu_length: u32,
    #[serde(default = "DimseConfig::default_max_associations")]
    pub max_associations: usize,
    /// Instances sent per C-STORE association in Direct-mode sends (plan-10).
    #[serde(default = "DimseConfig::default_cstore_chunk_size")]
    pub cstore_chunk_size: usize,
}

impl DimseConfig {
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            address: address.into(),
            ..Self::default()
        }
    }

    fn default_max_associations() -> usize {
        10
    }

    fn default_cstore_chunk_size() -> usize {
        25
    }

    pub fn effective_transfer_pdu_length(&self) -> u32 {
        if self.transfer_pdu_length > 0 {
            self.transfer_pdu_length
        } else {
            self.max_pdu_length
        }
    }
}

impl Default for DimseConfig {
    fn default() -> Self {
        Self {
            name: None,
            address: String::new(),
            retrieve_method: RetrieveMethod::default(),
            retrieve_mode: RetrieveMode::default(),
            move_aet: None,
            move_port: None,
            jwt_token: None,
            use_tls: false,
            tls_server_name: None,
            tls_client_cert: None,
            tls_client_key: None,
            query_on_connect: default_query_on_connect(),
            default_query: None,
            send_only: false,
            archive_cache: ArchiveCacheMode::default(),
            instance_cache: false,
            rt_metadata_query: RtMetadataQuery::default(),
            calling_ae_title: "DICOM_BROWSER".to_owned(),
            connection_timeout_secs: 10,
            response_timeout_secs: 0,
            max_pdu_length: 262_144,
            transfer_pdu_length: 0,
            max_associations: Self::default_max_associations(),
            cstore_chunk_size: Self::default_cstore_chunk_size(),
        }
    }
}

impl DicomConnection for DimseConfig {
    fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
    fn address(&self) -> &str {
        &self.address
    }
}

// ---------------------------------------------------------------------------
// Connection enum
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Connection {
    Dimse(DimseConfig),
    DicomWeb(DicomWebConfig),
    Fhir(FhirConfig),
    FileSystem(FileSystemConfig),
}

impl Connection {
    pub fn address(&self) -> &str {
        match self {
            Connection::Dimse(c) => c.address(),
            Connection::DicomWeb(c) => c.address(),
            Connection::Fhir(c) => c.address(),
            Connection::FileSystem(c) => c.address(),
        }
    }

    pub fn name(&self) -> Option<&str> {
        match self {
            Connection::Dimse(c) => c.name(),
            Connection::DicomWeb(c) => c.name(),
            Connection::Fhir(c) => c.name(),
            Connection::FileSystem(c) => c.name(),
        }
    }

    /// Whether the archive should be queried immediately after connecting.
    pub fn query_on_connect(&self) -> bool {
        match self {
            Connection::Dimse(c) => c.query_on_connect,
            Connection::DicomWeb(c) => c.query_on_connect,
            Connection::Fhir(c) => c.query_on_connect,
            Connection::FileSystem(c) => c.query_on_connect,
        }
    }

    /// Whether this is a send-only target rather than a browsable archive.
    /// A FHIR server is never one: nothing can be sent to it.
    pub fn send_only(&self) -> bool {
        match self {
            Connection::Dimse(c) => c.send_only,
            Connection::DicomWeb(c) => c.send_only,
            Connection::Fhir(_) => false,
            Connection::FileSystem(c) => c.send_only,
        }
    }

    /// Mark (or unmark) this as a send-only target. No-op for FHIR.
    pub fn set_send_only(&mut self, send_only: bool) {
        match self {
            Connection::Dimse(c) => c.send_only = send_only,
            Connection::DicomWeb(c) => c.send_only = send_only,
            Connection::Fhir(_) => {}
            Connection::FileSystem(c) => c.send_only = send_only,
        }
    }

    /// The connection's default search term, if one is set and not blank.
    pub fn default_query(&self) -> Option<&str> {
        let q = match self {
            Connection::Dimse(c) => c.default_query.as_deref(),
            Connection::DicomWeb(c) => c.default_query.as_deref(),
            Connection::Fhir(c) => c.default_query.as_deref(),
            Connection::FileSystem(c) => c.default_query.as_deref(),
        };
        q.map(str::trim).filter(|q| !q.is_empty())
    }

    /// What this connection may remember about its archive between sessions
    /// (plan-46 §6.1).
    ///
    /// A filesystem connection is always [`ArchiveCacheMode::Off`] here: it
    /// keeps no snapshot because its own index already is one, and painting a
    /// second copy beside it could only contradict it (plan-46 §3).
    pub fn archive_cache(&self) -> ArchiveCacheMode {
        match self {
            Connection::Dimse(c) => c.archive_cache,
            Connection::DicomWeb(c) => c.archive_cache,
            Connection::Fhir(c) => c.archive_cache,
            Connection::FileSystem(_) => ArchiveCacheMode::Off,
        }
    }

    /// Whether the RT bundle sweep may read RT metadata by query (plan-57).
    /// `Off` for the kinds that cannot ask at all.
    pub fn rt_metadata_query(&self) -> RtMetadataQuery {
        match self {
            Connection::Dimse(c) => c.rt_metadata_query,
            Connection::DicomWeb(c) => c.rt_metadata_query,
            Connection::Fhir(_) | Connection::FileSystem(_) => RtMetadataQuery::Off,
        }
    }

    /// Whether this connection opted in to the local instance cache
    /// (plan-50 §5.2). Always `false` for a filesystem connection: its data is
    /// already local.
    pub fn instance_cache(&self) -> bool {
        match self {
            Connection::Dimse(c) => c.instance_cache,
            Connection::DicomWeb(c) => c.instance_cache,
            Connection::Fhir(c) => c.instance_cache,
            Connection::FileSystem(_) => false,
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            Connection::Dimse(c) => c.display_label(),
            Connection::DicomWeb(c) => c.display_label(),
            Connection::Fhir(c) => c.display_label(),
            Connection::FileSystem(c) => c.display_label(),
        }
    }

    pub fn address_mut(&mut self) -> &mut String {
        match self {
            Connection::Dimse(c) => &mut c.address,
            Connection::DicomWeb(c) => &mut c.address,
            Connection::Fhir(c) => &mut c.address,
            Connection::FileSystem(c) => &mut c.address,
        }
    }

    pub fn name_mut(&mut self) -> &mut Option<String> {
        match self {
            Connection::Dimse(c) => &mut c.name,
            Connection::DicomWeb(c) => &mut c.name,
            Connection::Fhir(c) => &mut c.name,
            Connection::FileSystem(c) => &mut c.name,
        }
    }

    /// The configured mutual-TLS identity: the certificate path and, when the
    /// key is in a separate file, the key path. `None` when no certificate is
    /// set, and always for a filesystem connection.
    pub fn client_identity_paths(&self) -> Option<(&str, Option<&str>)> {
        let (cert, key) = match self {
            Connection::Dimse(c) => (&c.tls_client_cert, &c.tls_client_key),
            Connection::DicomWeb(c) => (&c.tls_client_cert, &c.tls_client_key),
            Connection::Fhir(c) => (&c.tls_client_cert, &c.tls_client_key),
            Connection::FileSystem(_) => return None,
        };
        Some((non_blank(cert)?, non_blank(key)))
    }

    /// What ATNA mode refuses about this connection (plan-70 §3, ITI-19), as
    /// the message the user sees, or `None` when it may connect. Pure: the
    /// caller decides whether ATNA mode is on. A filesystem connection is no
    /// network node and always passes.
    pub fn atna_violation(&self) -> Option<String> {
        let reason = match self {
            Connection::FileSystem(_) => return None,
            Connection::Dimse(c) if !(c.use_tls || c.address.trim().starts_with("dimses://")) => {
                "it needs TLS: switch on \"DIMSE over TLS\" for this connection"
            }
            Connection::DicomWeb(DicomWebConfig { address, .. })
            | Connection::Fhir(FhirConfig { address, .. })
                if !address
                    .trim()
                    .get(..8)
                    .is_some_and(|s| s.eq_ignore_ascii_case("https://")) =>
            {
                "it needs TLS: the URL must start with https://"
            }
            _ if self.client_identity_paths().is_none() => {
                "it needs a client certificate (mutual TLS): set one for this connection"
            }
            // The transient C-MOVE SCP accepts plain, unauthenticated TCP
            // (plan-70 §3, step 5): instances would arrive outside ITI-19.
            Connection::Dimse(c) if c.retrieve_method == RetrieveMethod::CMove && !c.send_only => {
                "C-MOVE retrieval receives over a listener without TLS: switch the retrieve \
                 method to C-GET"
            }
            _ => return None,
        };
        Some(format!(
            "Refused by ATNA mode (Settings → ATNA / Audit): {reason}."
        ))
    }

    /// Human-readable backend type, e.g. for tab hover tooltips.
    pub fn kind_label(&self) -> &'static str {
        match self {
            Connection::Dimse(_) => "DIMSE",
            Connection::DicomWeb(_) => "DICOMWeb",
            Connection::Fhir(_) => "FHIR",
            Connection::FileSystem(_) => "File System",
        }
    }

    /// Icon glyph for the backend type, shown on browser tabs. All are in
    /// egui's bundled icon font.
    pub fn kind_icon(&self) -> &'static str {
        match self {
            Connection::Dimse(_) => "🖧",
            Connection::DicomWeb(_) => "🌐",
            Connection::Fhir(_) => "🔥",
            Connection::FileSystem(_) => "🗁",
        }
    }

    /// Derive a display name from the address: `host:port` for DIMSE, the URL
    /// host for DICOMweb/FHIR, the last path component for filesystem folders.
    /// Falls back to the raw address when nothing sensible can be extracted.
    pub fn derived_name(&self) -> String {
        match self {
            Connection::Dimse(c) => derive_dimse_name(&c.address),
            Connection::DicomWeb(c) => derive_url_name(&c.address),
            Connection::Fhir(c) => derive_url_name(&c.address),
            Connection::FileSystem(c) => derive_path_name(&c.address),
        }
    }

    /// Fill in a derived name when none is set. Connection names are mandatory
    /// (tab labels); this keeps legacy configs and ad-hoc addresses valid.
    pub fn ensure_name(&mut self) {
        let missing = self.name().is_none_or(|n| n.trim().is_empty());
        if missing {
            let name = self.derived_name();
            if !name.is_empty() {
                *self.name_mut() = Some(name);
            }
        }
    }
}

fn non_blank(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn derive_dimse_name(address: &str) -> String {
    let addr = address.trim();
    let base = addr
        .strip_prefix("dimses://")
        .or_else(|| addr.strip_prefix("dimse://"))
        .unwrap_or(addr)
        .trim_end_matches('/');
    // AET@host:port → host:port
    let host_port = base.rsplit('@').next().unwrap_or(base);
    if host_port.is_empty() {
        addr.to_owned()
    } else {
        host_port.to_owned()
    }
}

fn derive_url_name(address: &str) -> String {
    let addr = address.trim();
    let rest = addr
        .strip_prefix("https://")
        .or_else(|| addr.strip_prefix("http://"))
        .unwrap_or(addr);
    let host = rest.split('/').next().unwrap_or("");
    // strip userinfo if present
    let host = host.rsplit('@').next().unwrap_or(host);
    if host.is_empty() {
        addr.to_owned()
    } else {
        host.to_owned()
    }
}

fn derive_path_name(address: &str) -> String {
    let trimmed = address.trim().trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| address.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn derive_name_dimse() {
        assert_eq!(
            derive_dimse_name("ORTHANC@pacs.local:4242"),
            "pacs.local:4242"
        );
        assert_eq!(
            derive_dimse_name("dimse://ORTHANC@pacs.local:4242/"),
            "pacs.local:4242"
        );
        assert_eq!(
            derive_dimse_name("dimses://pacs.local:4242"),
            "pacs.local:4242"
        );
        assert_eq!(derive_dimse_name("pacs.local:4242"), "pacs.local:4242");
    }

    #[test]
    fn derive_name_url() {
        assert_eq!(
            derive_url_name("https://pacs.example.org/dicom-web"),
            "pacs.example.org"
        );
        assert_eq!(derive_url_name("http://localhost:8042"), "localhost:8042");
        assert_eq!(derive_url_name("https://user@host.org/x"), "host.org");
    }

    #[test]
    fn derive_name_path() {
        assert_eq!(derive_path_name("/mnt/data/dcm/"), "dcm");
        assert_eq!(derive_path_name("/mnt/data/dcm"), "dcm");
        assert_eq!(derive_path_name("C:\\Users\\me\\dicom"), "dicom");
        assert_eq!(derive_path_name("/"), "/");
    }

    #[test]
    fn ensure_name_fills_only_missing() {
        let mut c = Connection::DicomWeb(DicomWebConfig::new("https://pacs.example.org/dicom-web"));
        c.ensure_name();
        assert_eq!(c.name(), Some("pacs.example.org"));

        let mut named = Connection::FileSystem(FileSystemConfig::new("/mnt/data/dcm"));
        *named.name_mut() = Some("My Files".to_owned());
        named.ensure_name();
        assert_eq!(named.name(), Some("My Files"));
    }

    #[test]
    fn config_open_tabs_roundtrip_and_migration() {
        let mut cfg = Config {
            connections: vec![Connection::FileSystem(FileSystemConfig::new(
                "/mnt/data/dcm",
            ))],
            last_connection_idx: Some(0),
            ..Config::default()
        };
        cfg.normalize();
        assert_eq!(cfg.open_tabs, vec!["/mnt/data/dcm".to_owned()]);
        assert_eq!(cfg.active_tab, Some(0));
        assert_eq!(cfg.connections[0].name(), Some("dcm"));

        let text = toml::to_string_pretty(&cfg).unwrap();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed.open_tabs, cfg.open_tabs);
        assert_eq!(parsed.active_tab, cfg.active_tab);
    }

    #[test]
    fn client_cert_paths_round_trip() {
        let mut dimse = DimseConfig::new("A@h:1");
        dimse.use_tls = true;
        dimse.tls_client_cert = Some("/etc/pki/client.pem".to_owned());
        dimse.tls_client_key = Some("/etc/pki/client-key.pem".to_owned());

        let text = toml::to_string_pretty(&dimse).unwrap();
        let parsed: DimseConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed, dimse);
    }

    #[test]
    fn http_client_cert_paths_round_trip() {
        let mut web = DicomWebConfig::new("https://x/dicom-web");
        web.tls_client_cert = Some("/pki/client.pem".to_owned());
        web.tls_client_key = Some("/pki/client-key.pem".to_owned());
        let parsed: DicomWebConfig =
            toml::from_str(&toml::to_string_pretty(&web).unwrap()).unwrap();
        assert_eq!(parsed, web);

        let mut fhir = FhirConfig::new("https://x/fhir");
        fhir.tls_client_cert = Some("/pki/client.pem".to_owned());
        let parsed: FhirConfig = toml::from_str(&toml::to_string_pretty(&fhir).unwrap()).unwrap();
        assert_eq!(parsed, fhir);
        assert_eq!(parsed.tls_client_key, None);
    }

    // ── Remembering an archive (plan-46 §6.1) ──────────────────────────

    /// The opt-out's whole point: a connection file written before plan-46 must
    /// keep parsing, and must gain the feature without being edited.
    #[test]
    fn a_connection_file_written_before_plan_46_gains_the_default() {
        let legacy_dimse = r#"
            address = "PACS@host:104"
            query_on_connect = true
            calling_ae_title = "DICOM_BROWSER"
            connection_timeout_secs = 10
            response_timeout_secs = 0
            max_pdu_length = 262144
        "#;
        let parsed: DimseConfig = toml::from_str(legacy_dimse).unwrap();
        assert_eq!(parsed.archive_cache, ArchiveCacheMode::RememberAndUpdate);

        let legacy_web = r#"address = "https://pacs.example.org/dicom-web""#;
        let parsed: DicomWebConfig = toml::from_str(legacy_web).unwrap();
        assert_eq!(parsed.archive_cache, ArchiveCacheMode::RememberAndUpdate);

        let legacy_fhir = r#"address = "https://fhir.example.org/fhir""#;
        let parsed: FhirConfig = toml::from_str(legacy_fhir).unwrap();
        assert_eq!(parsed.archive_cache, ArchiveCacheMode::RememberAndUpdate);
    }

    // ── Instance encoding (plan-49) ────────────────────────────────────

    #[test]
    fn a_connection_without_instance_encoding_is_part10_and_stays_unwritten() {
        let legacy_web = r#"address = "https://pacs.example.org/dicom-web""#;
        let parsed: DicomWebConfig = toml::from_str(legacy_web).unwrap();
        assert_eq!(parsed.instance_encoding, InstanceEncoding::Part10);

        let text = toml::to_string_pretty(&parsed).unwrap();
        assert!(
            !text.contains("instance_encoding"),
            "the default must not be written back: {text}"
        );
    }

    #[test]
    fn json_instance_encoding_round_trips() {
        let mut web = DicomWebConfig::new("https://pacs.example.org/dicom-web");
        web.instance_encoding = InstanceEncoding::Json;
        let text = toml::to_string_pretty(&web).unwrap();
        assert!(text.contains("instance_encoding = \"json\""), "{text}");
        let parsed: DicomWebConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed.instance_encoding, InstanceEncoding::Json);
    }

    #[test]
    fn every_archive_cache_mode_round_trips_through_serde() {
        for mode in ArchiveCacheMode::ALL {
            let mut web = DicomWebConfig::new("https://pacs.example.org/dicom-web");
            web.archive_cache = mode;
            let parsed: DicomWebConfig =
                toml::from_str(&toml::to_string_pretty(&web).unwrap()).unwrap();
            assert_eq!(parsed.archive_cache, mode, "{mode:?}");
        }
    }

    /// `auto` is the default and is not written, so existing connection files
    /// stay unchanged; `off` round-trips (plan-57 §5).
    #[test]
    fn rt_metadata_query_defaults_to_auto_and_round_trips() {
        let web = DicomWebConfig::new("https://pacs.example.org/dicom-web");
        let text = toml::to_string_pretty(&web).unwrap();
        assert!(!text.contains("rt_metadata_query"), "{text}");
        let parsed: DicomWebConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed.rt_metadata_query, RtMetadataQuery::Auto);

        let dimse = DimseConfig {
            rt_metadata_query: RtMetadataQuery::Off,
            ..DimseConfig::default()
        };
        let text = toml::to_string_pretty(&dimse).unwrap();
        assert!(text.contains("rt_metadata_query = \"off\""), "{text}");
        let parsed: DimseConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed.rt_metadata_query, RtMetadataQuery::Off);
        assert_eq!(
            Connection::Dimse(parsed).rt_metadata_query(),
            RtMetadataQuery::Off
        );
    }

    /// A filesystem connection keeps no snapshot — its own index already is one
    /// — so there is nothing for the setting to switch (plan-46 §3).
    #[test]
    fn a_filesystem_connection_never_remembers_a_separate_tree() {
        let fs = Connection::FileSystem(FileSystemConfig::new("/mnt/data/dcm"));
        assert_eq!(fs.archive_cache(), ArchiveCacheMode::Off);
    }

    /// The per-connection opt-out is honoured at exactly one place — the
    /// backend build site — and `Off` there means "no probe", which every
    /// caller already reads as "always sweep" (plan-46 §6.3).
    #[test]
    fn a_connection_set_to_off_gets_no_delta_probe() {
        let mut web = DicomWebConfig::new("https://pacs.example.org/dicom-web");
        web.archive_cache = ArchiveCacheMode::Off;
        let built = crate::backend::build_backend(Connection::DicomWeb(web.clone()));
        assert!(built.delta.is_none());
        // It is the setting doing it, not the backend kind: the same connection
        // in the default mode does get one.
        web.archive_cache = ArchiveCacheMode::RememberAndUpdate;
        let built = crate::backend::build_backend(Connection::DicomWeb(web));
        assert!(built.delta.is_some());
    }

    #[test]
    fn config_without_client_cert_keys_still_loads() {
        // Files written before mutual TLS existed must keep working, and a
        // connection with no client certificate must not write the keys.
        let dimse = DimseConfig::new("A@h:1");
        let text = toml::to_string_pretty(&dimse).unwrap();
        assert!(!text.contains("tls_client_cert"), "{text}");

        let parsed: DimseConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed.tls_client_cert, None);
        assert_eq!(parsed.tls_client_key, None);
    }

    // ── Default query (#166) ───────────────────────────────────────────

    #[test]
    fn a_connection_without_default_query_has_none() {
        let parsed: FileSystemConfig = toml::from_str(r#"address = "/data""#).unwrap();
        assert_eq!(parsed.default_query, None);
        assert_eq!(Connection::FileSystem(parsed).default_query(), None);
    }

    #[test]
    fn default_query_round_trips_and_is_omitted_when_unset() {
        let mut dimse = DimseConfig::new("A@h:1");
        assert!(
            !toml::to_string_pretty(&dimse)
                .unwrap()
                .contains("default_query")
        );

        dimse.default_query = Some("DOE^*".to_owned());
        let parsed: DimseConfig = toml::from_str(&toml::to_string_pretty(&dimse).unwrap()).unwrap();
        assert_eq!(parsed, dimse);
        assert_eq!(Connection::Dimse(parsed).default_query(), Some("DOE^*"));
    }

    #[test]
    fn a_blank_default_query_counts_as_none() {
        let mut web = DicomWebConfig::new("https://x/dicom-web");
        web.default_query = Some("   ".to_owned());
        assert_eq!(Connection::DicomWeb(web).default_query(), None);
    }

    // ── Send-only targets (#163) ───────────────────────────────────────

    #[test]
    fn a_connection_is_browsable_unless_marked_send_only() {
        let legacy_web = r#"address = "https://pacs.example.org/dicom-web""#;
        let parsed: DicomWebConfig = toml::from_str(legacy_web).unwrap();
        assert!(!parsed.send_only);

        let dimse = DimseConfig::new("PACS@host:104");
        assert!(
            !toml::to_string_pretty(&dimse)
                .unwrap()
                .contains("send_only")
        );
    }

    #[test]
    fn send_only_round_trips() {
        for mut conn in [
            Connection::Dimse(DimseConfig::new("TPS@tps:11112")),
            Connection::DicomWeb(DicomWebConfig::new("https://x/dicom-web")),
            Connection::FileSystem(FileSystemConfig::new("/export")),
        ] {
            conn.set_send_only(true);
            let text = toml::to_string_pretty(&Config {
                connections: vec![conn.clone()],
                ..Config::default()
            })
            .unwrap();
            let parsed: Config = toml::from_str(&text).unwrap();
            assert_eq!(parsed.connections, vec![conn]);
            assert!(parsed.connections[0].send_only());
        }
    }

    // ── ATNA connection policy (plan-70 §3) ────────────────────────────

    #[test]
    fn atna_mode_admits_only_mutual_tls_network_nodes() {
        let cert = Some("/pki/client.pem".to_owned());

        let mut dimse = DimseConfig::new("PACS@host:2762");
        let refused = |c: Connection| c.atna_violation();
        assert!(
            refused(Connection::Dimse(dimse.clone()))
                .unwrap()
                .contains("DIMSE over TLS")
        );
        dimse.use_tls = true;
        assert!(
            refused(Connection::Dimse(dimse.clone()))
                .unwrap()
                .contains("client certificate")
        );
        dimse.tls_client_cert = cert.clone();
        assert_eq!(refused(Connection::Dimse(dimse.clone())), None);
        // The scheme switches TLS on as well as the checkbox does.
        let mut by_scheme = DimseConfig::new("dimses://PACS@host:2762");
        by_scheme.tls_client_cert = cert.clone();
        assert_eq!(refused(Connection::Dimse(by_scheme)), None);
        // The C-MOVE listener is not TLS-capable yet; a send-only
        // destination never retrieves, so it needs none.
        dimse.retrieve_method = RetrieveMethod::CMove;
        assert!(
            refused(Connection::Dimse(dimse.clone()))
                .unwrap()
                .contains("C-GET")
        );
        dimse.send_only = true;
        assert_eq!(refused(Connection::Dimse(dimse.clone())), None);
        dimse.retrieve_method = RetrieveMethod::CGet;
        dimse.send_only = false;
        // A blank path is no identity.
        dimse.tls_client_cert = Some("  ".to_owned());
        assert!(refused(Connection::Dimse(dimse)).is_some());

        let mut web = DicomWebConfig::new("http://pacs/dicom-web");
        web.tls_client_cert = cert.clone();
        assert!(
            refused(Connection::DicomWeb(web.clone()))
                .unwrap()
                .contains("https://")
        );
        web.address = "HTTPS://pacs/dicom-web".to_owned();
        assert_eq!(refused(Connection::DicomWeb(web.clone())), None);
        web.tls_client_cert = None;
        assert!(
            refused(Connection::DicomWeb(web))
                .unwrap()
                .contains("client certificate")
        );

        let mut fhir = FhirConfig::new("https://fhir/r4");
        assert!(refused(Connection::Fhir(fhir.clone())).is_some());
        fhir.tls_client_cert = cert;
        assert_eq!(refused(Connection::Fhir(fhir)), None);

        assert_eq!(
            refused(Connection::FileSystem(FileSystemConfig::new("/data"))),
            None
        );
        // Every refusal names the switch that causes it.
        let msg = refused(Connection::Dimse(DimseConfig::new("A@h:1"))).unwrap();
        assert!(msg.contains("ATNA / Audit"), "{msg}");
    }

    #[test]
    fn a_fhir_server_is_never_send_only() {
        let mut fhir = Connection::Fhir(FhirConfig::new("https://x/fhir"));
        fhir.set_send_only(true);
        assert!(!fhir.send_only());
    }
}
