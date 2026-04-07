use serde::{Deserialize, Serialize};
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Manufacturer / organization root UIDs
// Ordered longest-prefix-first so the most specific match wins.
// ---------------------------------------------------------------------------

pub static MANUFACTURER_ROOT_UIDS: &[(&str, &str)] = &[
    ("medPhoton",                          "1.2.826.0.1.3680043.2.940"),
    ("pydicom",                            "1.2.826.0.1.3680043.8.498"),
    ("Medical Connections",               "1.2.826.0.1.3680043"),
    ("Toshiba Medical Systems",           "1.2.392.200036.9116"),
    ("Siemens (DIN)",                     "1.2.276.0.76.3.1.8"),
    ("CMS (Elekta)",                      "2.16.840.1.114337"),
    ("ViewRay",                           "2.16.840.1.114493"),
    ("OFFIS",                             "1.2.276.0.7230010"),
    ("Helax (Elekta)",                    "1.3.6.1.4.1.2452"),
    ("RaySearch",                         "1.2.752.243.1.1"),
    ("Accuray",                           "1.2.840.114358"),
    ("Hologic",                           "1.2.840.113681"),
    ("Elekta",                            "1.2.840.113854"),
    ("Merge",                             "1.2.840.113669"),
    ("GE",                                "1.2.840.113619"),
    ("JIRA",                              "1.2.392.200036"),
    ("Agfa",                              "1.2.124.113532"),
    ("Siemens (ECMA)",                    "1.3.12.2.1107"),
    ("Philips",                           "1.3.46.670589"),
    ("DICOM Standard",                    "1.2.840.10008"),
    ("Brainlab",                          "1.2.276.0.20"),
    ("Varian",                            "1.2.246.352"),
    ("dcm4che",                           "1.2.40.0.13"),
    ("Universal Unique Identifier (UUID)", "2.25"),
];

/// Try to identify the originating manufacturer / organization for a UID by
/// matching known root prefixes. Returns the name if found.
pub fn resolve_uid_manufacturer(uid: &str) -> Option<&'static str> {
    MANUFACTURER_ROOT_UIDS
        .iter()
        .find(|(_, root)| uid.starts_with(root))
        .map(|(name, _)| *name)
}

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

/// A saved connection with optional metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionEntry {
    /// Connection address: AET@host:port, http://…, or /path.
    pub address: String,
    /// Optional user-given display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Retrieval protocol for DIMSE connections.
    #[serde(default)]
    pub retrieve_method: RetrieveMethod,
    /// AET our local C-MOVE listener registers under (C-MOVE only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_aet: Option<String>,
    /// TCP port our local C-MOVE listener binds to (C-MOVE only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_port: Option<u16>,
}

impl ConnectionEntry {
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            address: address.into(),
            name: None,
            retrieve_method: RetrieveMethod::default(),
            move_aet: None,
            move_port: None,
        }
    }

    /// Label shown in dropdowns: "Name (address)" or just "address".
    pub fn display_label(&self) -> String {
        match &self.name {
            Some(n) if !n.is_empty() => format!("{} ({})", n, self.address),
            _ => self.address.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub dimse: DimseConfig,
    /// Saved connections (replaces the old plain address_history).
    #[serde(default)]
    pub connections: Vec<ConnectionEntry>,
    #[serde(default)]
    pub last_address: String,
}

/// How series pixel data is retrieved via DIMSE.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetrieveMode {
    /// Single SERIES-level C-GET association.  The SCP pushes all instances
    /// as sequential C-STORE sub-operations inside that one association.
    /// Minimises association-handshake overhead.
    SeriesGet,
    /// One IMAGE-level C-GET association per instance, run in parallel (up to
    /// `max_associations` at a time).  May be faster when the SCP is the
    /// bottleneck per-association rather than per-dataset.
    ParallelInstanceGet,
}

impl Default for RetrieveMode {
    fn default() -> Self { RetrieveMode::SeriesGet }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DimseConfig {
    /// AE title this application uses when initiating associations.
    pub calling_ae_title: String,
    /// TCP connect timeout in seconds.
    pub connection_timeout_secs: u64,
    /// DIMSE response timeout in seconds.
    pub response_timeout_secs: u64,
    /// Maximum PDU length announced for C-FIND and C-STORE associations.
    /// Keep this at 65535 or below for broad compatibility.
    pub max_pdu_length: u32,
    /// Maximum PDU length announced for C-GET (retrieval) associations.
    /// Larger values reduce PDU fragmentation on pixel-data transfers.
    /// Common values: 65536, 1048576 (1 MB), 4194304 (4 MB).
    /// Defaults to `max_pdu_length` when absent or 0.
    #[serde(default)]
    pub transfer_pdu_length: u32,
    /// Maximum number of simultaneous associations to the SCP.
    /// All operations (C-FIND, C-GET, C-STORE) share this pool.
    /// Set to the SCP's configured association limit.
    #[serde(default = "DimseConfig::default_max_associations")]
    pub max_associations: usize,
    /// How series pixel data is retrieved.
    /// "series_get" (default) or "parallel_instance_get".
    #[serde(default)]
    pub retrieve_mode: RetrieveMode,
}

impl DimseConfig {
    fn default_max_associations() -> usize { 10 }

    /// Returns the PDU length to use for C-GET (retrieval) associations.
    /// Falls back to `max_pdu_length` when `transfer_pdu_length` is 0.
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
            calling_ae_title: "DICOM_BROWSER".to_owned(),
            connection_timeout_secs: 10,
            response_timeout_secs: 0,
            max_pdu_length: 65_536,
            max_associations: Self::default_max_associations(),
            retrieve_mode: RetrieveMode::default(),
            transfer_pdu_length: 0,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dimse: DimseConfig::default(),
            connections: Vec::new(),
            last_address: String::new(),
        }
    }
}

impl Config {
    pub fn load_or_default() -> Self {
        let path = config_path();
        if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(s) => toml::from_str(&s).unwrap_or_default(),
                Err(_) => Config::default(),
            }
        } else {
            let cfg = Config::default();
            // Write defaults so the user has a starting point to edit.
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(s) = toml::to_string_pretty(&cfg) {
                let _ = std::fs::write(&path, s);
            }
            cfg
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = config_path();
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

fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}
