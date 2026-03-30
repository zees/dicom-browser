use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub dimse: DimseConfig,
    #[serde(default)]
    pub address_history: Vec<String>,
    #[serde(default)]
    pub last_address: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DimseConfig {
    /// AE title this application uses when initiating associations.
    pub calling_ae_title: String,
    /// TCP connect timeout in seconds.
    pub connection_timeout_secs: u64,
    /// DIMSE response timeout in seconds.
    pub response_timeout_secs: u64,
    /// Maximum PDU length announced to the remote SCP.
    pub max_pdu_length: u32,
}

impl Default for DimseConfig {
    fn default() -> Self {
        Self {
            calling_ae_title: "DICOM_BROWSER".to_owned(),
            connection_timeout_secs: 10,
            response_timeout_secs: 30,
            max_pdu_length: 16_384,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dimse: DimseConfig::default(),
            address_history: Vec::new(),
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

fn config_path() -> PathBuf {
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
            .join("config.toml")
    }
    #[cfg(windows)]
    {
        std::env::var("APPDATA")
            .map(|a| PathBuf::from(a).join("dicom_browser").join("config.toml"))
            .unwrap_or_else(|_| PathBuf::from("dicom_browser.toml"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        PathBuf::from("dicom_browser.toml")
    }
}
