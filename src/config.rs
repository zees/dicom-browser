use serde::{Deserialize, Serialize};
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Manufacturer / organization root UIDs
// ---------------------------------------------------------------------------

pub static MANUFACTURER_ROOT_UIDS: &[(&str, &str)] = &[
    ("medPhoton", "1.2.826.0.1.3680043.2.940"),
    ("pydicom", "1.2.826.0.1.3680043.8.498"),
    ("Medical Connections", "1.2.826.0.1.3680043"),
    ("Toshiba Medical Systems", "1.2.392.200036.9116"),
    ("Siemens (DIN)", "1.2.276.0.76.3.1.8"),
    ("CMS (Elekta)", "2.16.840.1.114337"),
    ("ViewRay", "2.16.840.1.114493"),
    ("OFFIS", "1.2.276.0.7230010"),
    ("Helax (Elekta)", "1.3.6.1.4.1.2452"),
    ("RaySearch", "1.2.752.243.1.1"),
    ("Accuray", "1.2.840.114358"),
    ("Hologic", "1.2.840.113681"),
    ("Elekta", "1.2.840.113854"),
    ("Merge", "1.2.840.113669"),
    ("GE", "1.2.840.113619"),
    ("JIRA", "1.2.392.200036"),
    ("Agfa", "1.2.124.113532"),
    ("Siemens (ECMA)", "1.3.12.2.1107"),
    ("Philips", "1.3.46.670589"),
    ("United Imaging", "1.2.156.112605"),
    ("DICOM Standard", "1.2.840.10008"),
    ("Brainlab", "1.2.276.0.20"),
    ("Varian", "1.2.246.352"),
    ("dcm4che", "1.2.40.0.13"),
    ("Universal Unique Identifier (UUID)", "2.25"),
];

/// Try to identify the originating manufacturer / organization for a UID.
pub fn resolve_uid_manufacturer(uid: &str) -> Option<&'static str> {
    MANUFACTURER_ROOT_UIDS
        .iter()
        .find(|(_, root)| uid.starts_with(root))
        .map(|(name, _)| *name)
}

/// Return the most informative human-readable label for a DICOM UID.
///
/// Resolution order:
/// 1. Transfer syntax name from `dicom-transfer-syntax-registry`
///    (e.g. `"1.2.840.10008.1.2.1"` → `"Explicit VR Little Endian"`)
/// 2. SOP class / well-known UID name from `dicom-dictionary-std`
///    (e.g. a Storage SOP class UID → its DICOM standard name)
/// 3. Manufacturer / organisation root prefix (e.g. `"Siemens"`)
///
/// Returns `None` when none of the lookups match.
pub fn resolve_uid_label(uid: &str) -> Option<String> {
    use dicom_core::dictionary::UidDictionary as _;
    use dicom_dictionary_std::StandardSopClassDictionary;
    use dicom_transfer_syntax_registry::{TransferSyntaxIndex as _, TransferSyntaxRegistry};

    // 1. Transfer syntax registry
    if let Some(ts) = TransferSyntaxRegistry.get(uid) {
        return Some(ts.name().to_owned());
    }

    // 2. SOP class / well-known UID dictionary
    if let Some(entry) = StandardSopClassDictionary.by_uid(uid) {
        return Some(entry.name.to_owned());
    }

    // 3. Manufacturer / organisation root prefix
    resolve_uid_manufacturer(uid).map(|s| s.to_owned())
}

// ---------------------------------------------------------------------------
// Shared enums
// ---------------------------------------------------------------------------

/// Whether to use C-GET or C-MOVE to retrieve data from the remote SCP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RetrieveMethod {
    /// C-GET: SCP pushes instances inside the same association (default).
    #[default]
    CGet,
    /// C-MOVE: SCP sends instances to a separate local listener.
    CMove,
}

/// How series pixel data is retrieved via DIMSE.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum RetrieveMode {
    /// Single SERIES-level C-GET association.
    #[default]
    SeriesGet,
    /// One IMAGE-level C-GET association per instance, run in parallel.
    ParallelInstanceGet,
}

/// Application-level log verbosity stored in settings.toml.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub fn label(self) -> &'static str {
        match self {
            LogLevel::Error => "Error",
            LogLevel::Warn => "Warn",
            LogLevel::Info => "Info",
            LogLevel::Debug => "Debug",
            LogLevel::Trace => "Trace",
        }
    }

    pub fn to_level_filter(self) -> log::LevelFilter {
        match self {
            LogLevel::Error => log::LevelFilter::Error,
            LogLevel::Warn => log::LevelFilter::Warn,
            LogLevel::Info => log::LevelFilter::Info,
            LogLevel::Debug => log::LevelFilter::Debug,
            LogLevel::Trace => log::LevelFilter::Trace,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ImageInterpolation {
    /// Bilinear filtering — smoother appearance at non-1:1 zoom (default).
    #[default]
    Linear,
    /// Nearest-neighbor — shows the actual pixel grid without blurring.
    Nearest,
}

impl ImageInterpolation {
    pub fn label(self) -> &'static str {
        match self {
            ImageInterpolation::Linear => "Linear",
            ImageInterpolation::Nearest => "Nearest (no interpolation)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ContourDisplay {
    /// SDF + marching tetrahedra mesh; smooth iso-surface re-sliced in all
    /// three views (default — used for clinical display).
    #[default]
    Smoothed,
    /// Show the RTSS contours as-recorded: polygon edges at the contour plane
    /// in axial; straight bridges between adjacent contour planes in
    /// coronal / sagittal. No smoothing or interpolation. DVH always uses
    /// the smoothed mesh regardless of this setting.
    Raw,
}

impl ContourDisplay {
    pub fn label(self) -> &'static str {
        match self {
            ContourDisplay::Smoothed => "Smoothed (mesh)",
            ContourDisplay::Raw => "Raw (no smoothing)",
        }
    }
}

/// How aggressively the 3D pane pre-blurs the CT volume before extracting
/// skin/bone iso-surfaces. Higher = smoother mesh, slightly less detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IsoSurfaceSmoothing {
    /// No pre-blur — bumpiest, most detail.
    Coarse,
    /// One pass of a 3×3×3 box blur (default).
    #[default]
    Medium,
    /// Two box-blur passes — smoothest, loses fine surface detail.
    Smooth,
}

/// Where the instance viewer's tab bar is placed relative to the views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TabBarPosition {
    /// Tabs stacked vertically along the left edge of the viewer (default).
    #[default]
    Left,
    /// Tabs laid out horizontally across the top of the viewer.
    Top,
}

impl TabBarPosition {
    pub fn label(self) -> &'static str {
        match self {
            TabBarPosition::Left => "Left of the views (stacked)",
            TabBarPosition::Top => "On top of the views (horizontal)",
        }
    }
}

impl IsoSurfaceSmoothing {
    pub fn label(self) -> &'static str {
        match self {
            IsoSurfaceSmoothing::Coarse => "Coarse (no smoothing)",
            IsoSurfaceSmoothing::Medium => "Medium",
            IsoSurfaceSmoothing::Smooth => "Smooth",
        }
    }

    /// Number of 3×3×3 box-blur passes to apply to the HU volume.
    pub fn blur_passes(self) -> u32 {
        match self {
            IsoSurfaceSmoothing::Coarse => 0,
            IsoSurfaceSmoothing::Medium => 1,
            IsoSurfaceSmoothing::Smooth => 2,
        }
    }
}

/// Character set declared via SpecificCharacterSet (0008,0005) in outgoing
/// DIMSE C-FIND query identifiers. It tells the SCP how the query's non-ASCII
/// matching keys (e.g. a patient name search) are encoded, and how to encode
/// the values it returns. `None` omits the attribute entirely, reproducing the
/// legacy behaviour for archives that do not accept it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CFindCharacterSet {
    /// ISO_IR 192 — Unicode in UTF-8. Modern default.
    #[default]
    IsoIr192,
    /// ISO_IR 100 — Latin-1 (Western European).
    IsoIr100,
    /// ISO_IR 101 — Latin-2 (Central European).
    IsoIr101,
    /// ISO_IR 144 — Cyrillic.
    IsoIr144,
    /// Do not send SpecificCharacterSet — legacy 7-bit ASCII default repertoire.
    None,
}

impl CFindCharacterSet {
    /// The DICOM defined term for (0008,0005), or `None` when the attribute
    /// should be omitted from the C-FIND identifier.
    pub fn dicom_code(self) -> Option<&'static str> {
        match self {
            CFindCharacterSet::IsoIr192 => Some("ISO_IR 192"),
            CFindCharacterSet::IsoIr100 => Some("ISO_IR 100"),
            CFindCharacterSet::IsoIr101 => Some("ISO_IR 101"),
            CFindCharacterSet::IsoIr144 => Some("ISO_IR 144"),
            CFindCharacterSet::None => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CFindCharacterSet::IsoIr192 => "ISO_IR 192 — Unicode (UTF-8)",
            CFindCharacterSet::IsoIr100 => "ISO_IR 100 — Latin-1 (Western European)",
            CFindCharacterSet::IsoIr101 => "ISO_IR 101 — Latin-2 (Central European)",
            CFindCharacterSet::IsoIr144 => "ISO_IR 144 — Cyrillic",
            CFindCharacterSet::None => "Do not send (legacy 7-bit ASCII)",
        }
    }
}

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
    /// Query the archive immediately after connecting. When `false`, connecting
    /// only checks availability and prompts the user to search.
    #[serde(default = "default_query_on_connect")]
    pub query_on_connect: bool,
}

impl DicomWebConfig {
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            name: None,
            address: address.into(),
            jwt_token: None,
            query_on_connect: default_query_on_connect(),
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
/// DICOMweb endpoint discovered through `ImagingStudy.endpoint`. The JWT token
/// (if any) is sent as `Authorization: Bearer ...` to both the FHIR endpoint
/// and the discovered DICOMweb endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FhirConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jwt_token: Option<String>,
    /// Query the archive immediately after connecting. When `false`, connecting
    /// only checks availability and prompts the user to search.
    #[serde(default = "default_query_on_connect")]
    pub query_on_connect: bool,
    /// Base URL this server should use to reach *this* application's webhook for
    /// FHIR subscription notifications (scheme + host + port, e.g.
    /// `http://192.168.1.50:9090`). The `/webhook/fhir/{client_id}/{sub_id}` path
    /// is appended automatically. When empty, defaults to
    /// `http://localhost:{webhook_bind_port}`. Per-connection because network
    /// reachability of this client differs per server (LAN / NAT / proxy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_callback_url: Option<String>,
}

impl FhirConfig {
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            name: None,
            address: address.into(),
            jwt_token: None,
            query_on_connect: default_query_on_connect(),
            webhook_callback_url: None,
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
}

impl FileSystemConfig {
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            name: None,
            address: address.into(),
            query_on_connect: default_query_on_connect(),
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

    // --- Behaviour ---
    /// Query the archive immediately after connecting. When `false`, connecting
    /// issues a C-ECHO and prompts the user to search for a patient.
    #[serde(default = "default_query_on_connect")]
    pub query_on_connect: bool,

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
            query_on_connect: default_query_on_connect(),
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

    /// Human-readable backend type, e.g. for tab hover tooltips.
    pub fn kind_label(&self) -> &'static str {
        match self {
            Connection::Dimse(_) => "DIMSE",
            Connection::DicomWeb(_) => "DICOMWeb",
            Connection::Fhir(_) => "FHIR",
            Connection::FileSystem(_) => "File System",
        }
    }

    /// TLS state of this connection: `Some(true/false)` for network backends,
    /// `None` where TLS does not apply (filesystem).
    pub fn tls_enabled(&self) -> Option<bool> {
        match self {
            Connection::Dimse(c) => Some(c.use_tls),
            Connection::DicomWeb(c) => Some(c.address.trim().starts_with("https://")),
            Connection::Fhir(c) => Some(c.address.trim().starts_with("https://")),
            Connection::FileSystem(_) => None,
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

// ---------------------------------------------------------------------------
// Send destinations (shared across connections)
// ---------------------------------------------------------------------------

/// A named destination used by Send dialog push modes.
/// `Dimse` entries are used for C-MOVE Push; `DicomWeb` entries for SEND-RS Push.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SendDestination {
    /// DIMSE AE Title — used for C-MOVE Push (source SCP delivers directly to this AET).
    Dimse {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// AE Title as registered on the source SCP, e.g. "WORKSTATION".
        ae_title: String,
    },
    /// DICOMweb base URL — used for SEND-RS Push or Direct STOW-RS.
    DicomWeb {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        url: String,
    },
}

impl SendDestination {
    pub fn display_label(&self) -> String {
        match self {
            SendDestination::Dimse { name, ae_title } => {
                match name.as_deref().filter(|n| !n.is_empty()) {
                    Some(n) => format!("{n} ({ae_title})"),
                    None => ae_title.clone(),
                }
            }
            SendDestination::DicomWeb { name, url } => {
                match name.as_deref().filter(|n| !n.is_empty()) {
                    Some(n) => format!("{n} ({url})"),
                    None => url.clone(),
                }
            }
        }
    }

    pub fn address(&self) -> &str {
        match self {
            SendDestination::Dimse { ae_title, .. } => ae_title,
            SendDestination::DicomWeb { url, .. } => url,
        }
    }

    pub fn name_mut(&mut self) -> &mut Option<String> {
        match self {
            SendDestination::Dimse { name, .. } => name,
            SendDestination::DicomWeb { name, .. } => name,
        }
    }
}

// ---------------------------------------------------------------------------
// Top-level Config (connection history → connections.toml)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    pub connections: Vec<Connection>,
    /// Index into `connections` of the last-used connection.
    /// Legacy (pre browser-tabs); read for migration into `open_tabs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connection_idx: Option<usize>,
    /// Addresses of the browser tabs open when the app last exited, in tab
    /// order. Restored (and reconnected) on startup.
    #[serde(default)]
    pub open_tabs: Vec<String>,
    /// Index into `open_tabs` of the active browser tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab: Option<usize>,
    /// Named DICOM destinations shown in the Send dialog for push modes.
    #[serde(default)]
    pub send_destinations: Vec<SendDestination>,
}

impl Config {
    pub fn load_or_default() -> Self {
        let path = connections_path();
        // Migrate from the old config.toml name on first run after update.
        let old_path = config_dir().join("config.toml");
        if old_path.exists() && !path.exists() {
            let _ = std::fs::rename(&old_path, &path);
        }
        let mut cfg = if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(s) => toml::from_str(&s).unwrap_or_default(),
                Err(_) => Config::default(),
            }
        } else {
            let cfg = Config::default();
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(s) = toml::to_string_pretty(&cfg) {
                let _ = std::fs::write(&path, s);
            }
            cfg
        };
        cfg.normalize();
        cfg
    }

    /// Fill in derived names for legacy unnamed connections and migrate the
    /// legacy `last_connection_idx` into the `open_tabs` list.
    fn normalize(&mut self) {
        for conn in &mut self.connections {
            conn.ensure_name();
        }
        if self.open_tabs.is_empty()
            && let Some(addr) = self.last_address().map(str::to_owned)
        {
            self.open_tabs = vec![addr];
            self.active_tab = Some(0);
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = connections_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, text)
    }

    /// Return the address string for the last-used connection, if any.
    pub fn last_address(&self) -> Option<&str> {
        self.last_connection_idx
            .and_then(|i| self.connections.get(i))
            .map(|c| c.address())
    }
}

// ---------------------------------------------------------------------------
// AppSettings (app-wide settings → settings.toml)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub log_level: LogLevel,
    #[serde(default)]
    pub image_interpolation: ImageInterpolation,
    #[serde(default)]
    pub contour_display: ContourDisplay,
    /// Show small filled dots at contour vertices (axial) / computed crossings
    /// (coronal / sagittal) when `contour_display == Raw`. Hovering a dot
    /// shows its patient-mm coordinates.
    #[serde(default)]
    pub show_contour_vertices: bool,
    /// How heavily the 3D pane smooths the skin/bone iso-surfaces.
    #[serde(default)]
    pub iso_smoothing: IsoSurfaceSmoothing,
    /// Whether to draw the bone iso-surface in the 3D pane for CT volumes.
    /// Defaults to `true`; turning it off shows only the translucent skin
    /// envelope and is handy for getting an unobstructed view of RT
    /// structures inside the body. Non-CT volumes never render a bone
    /// surface, so this toggle is a no-op for them.
    #[serde(default = "default_show_bone_surface")]
    pub show_bone_surface: bool,
    /// Skip the 3-second splash screen on startup.
    #[serde(default)]
    pub disable_splash: bool,
    /// Where the instance viewer's tab bar is placed relative to the views.
    #[serde(default)]
    pub tab_bar_position: TabBarPosition,
    /// Character set declared in outgoing DIMSE C-FIND query identifiers via
    /// SpecificCharacterSet (0008,0005). Defaults to ISO_IR 192 (UTF-8).
    #[serde(default)]
    pub cfind_charset: CFindCharacterSet,
    /// Maximum time (seconds) to wait for a top-level patient/study query before
    /// it is cancelled. Applies to every backend. `0` disables the timeout.
    #[serde(default = "default_query_timeout_secs")]
    pub query_timeout_secs: u64,
    /// Stable per-install identifier embedded in FHIR subscription webhook paths
    /// (`.../webhook/fhir/{client_id}/{sub_id}`). Lets us recognize which
    /// server-side subscriptions belong to this client regardless of host/port.
    /// Empty until first use; [`AppSettings::ensure_client_id`] fills and
    /// persists it.
    #[serde(default)]
    pub client_id: String,
    /// Local TCP port the single FHIR webhook listener binds. One listener
    /// serves every subscription across all servers (routed by URL path); the
    /// server-reachable host is configured per FHIR connection.
    #[serde(default = "default_webhook_bind_port")]
    pub webhook_bind_port: u16,
}

fn default_webhook_bind_port() -> u16 {
    9090
}

fn default_show_bone_surface() -> bool {
    true
}

fn default_query_timeout_secs() -> u64 {
    10
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            log_level: LogLevel::default(),
            image_interpolation: ImageInterpolation::default(),
            contour_display: ContourDisplay::default(),
            show_contour_vertices: false,
            iso_smoothing: IsoSurfaceSmoothing::default(),
            show_bone_surface: default_show_bone_surface(),
            disable_splash: false,
            tab_bar_position: TabBarPosition::default(),
            cfind_charset: CFindCharacterSet::default(),
            query_timeout_secs: default_query_timeout_secs(),
            client_id: String::new(),
            webhook_bind_port: default_webhook_bind_port(),
        }
    }
}

impl AppSettings {
    /// Return the stable client id, generating and persisting a fresh UUID on
    /// first use. Called once at startup so FHIR subscription webhook paths have
    /// a stable identifier across restarts.
    pub fn ensure_client_id(&mut self) -> String {
        if self.client_id.is_empty() {
            self.client_id = uuid::Uuid::new_v4().to_string();
            let _ = self.save();
        }
        self.client_id.clone()
    }

    pub fn load_or_default() -> Self {
        let path = settings_path();
        if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(s) => toml::from_str(&s).unwrap_or_default(),
                Err(_) => AppSettings::default(),
            }
        } else {
            AppSettings::default()
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = settings_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, text)
    }
}

pub fn config_dir() -> PathBuf {
    #[cfg(unix)]
    {
        std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                std::env::var("HOME")
                    .map(|h| PathBuf::from(h).join(".config"))
                    .unwrap_or_else(|_| PathBuf::from("."))
            })
            .join("dicom_browser")
    }
    #[cfg(windows)]
    {
        std::env::var("APPDATA")
            .map(|a| PathBuf::from(a).join("dicom_browser"))
            .unwrap_or_else(|_| PathBuf::from("."))
    }
    #[cfg(not(any(unix, windows)))]
    {
        PathBuf::from(".")
    }
}

fn connections_path() -> PathBuf {
    config_dir().join("connections.toml")
}

fn settings_path() -> PathBuf {
    config_dir().join("settings.toml")
}

pub fn log_dir() -> PathBuf {
    config_dir().join("logs")
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn tls_enabled_per_kind() {
        assert_eq!(
            Connection::DicomWeb(DicomWebConfig::new("https://x/dicom-web")).tls_enabled(),
            Some(true)
        );
        assert_eq!(
            Connection::Fhir(FhirConfig::new("http://x/fhir")).tls_enabled(),
            Some(false)
        );
        assert_eq!(
            Connection::FileSystem(FileSystemConfig::new("/x")).tls_enabled(),
            None
        );
        let mut dimse = DimseConfig::new("A@h:1");
        dimse.use_tls = true;
        assert_eq!(Connection::Dimse(dimse).tls_enabled(), Some(true));
    }
}
