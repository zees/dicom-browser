use serde::{Deserialize, Serialize};
use std::path::PathBuf;

mod atna;
mod connections;
mod enums;
mod send_destinations;
mod settings;
mod telemetry;

pub use atna::*;
pub use connections::*;
pub use enums::*;
pub use send_destinations::*;
pub use settings::*;
pub use telemetry::*;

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
    /// Index into `open_tabs` of the active browser tab (with a split Tree
    /// View: the active tab of the focused pane).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab: Option<usize>,
    /// The pane of each `open_tabs` entry, parallel to it (plan-81). Missing or
    /// short ⇒ `Left`, so a config from before the split loads unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_tab_panes: Vec<PaneSide>,
    /// Index into `open_tabs` of the non-focused pane's active tab (plan-81).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_active_tab: Option<usize>,
    /// The split Tree View's layout; `None` = a single tree (plan-81).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_split: Option<TreeSplitLayout>,
    /// Named DICOM destinations shown in the Send dialog for push modes.
    #[serde(default)]
    pub send_destinations: Vec<SendDestination>,
}

/// The persisted part of a split Tree View (plan-81).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TreeSplitLayout {
    #[serde(default)]
    pub orientation: SplitOrientation,
    /// Divider position as a fraction of the Tree View, first pane's share.
    #[serde(default = "TreeSplitLayout::default_fraction")]
    pub fraction: f32,
}

impl TreeSplitLayout {
    pub const MIN_FRACTION: f32 = 0.2;
    pub const MAX_FRACTION: f32 = 0.8;

    fn default_fraction() -> f32 {
        0.5
    }

    /// The fraction kept inside its usable range (a hand-edited or corrupt
    /// config must not collapse a pane).
    pub fn clamped_fraction(&self) -> f32 {
        if self.fraction.is_finite() {
            self.fraction.clamp(Self::MIN_FRACTION, Self::MAX_FRACTION)
        } else {
            Self::default_fraction()
        }
    }
}

impl Default for TreeSplitLayout {
    fn default() -> Self {
        Self {
            orientation: SplitOrientation::default(),
            fraction: Self::default_fraction(),
        }
    }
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
        // Saved for many reasons (open tabs, layout); only a change to the
        // connection list is a Network Configuration event (plan-70 §5).
        let before = crate::audit::is_enabled().then(|| {
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| toml::from_str::<Config>(&s).ok())
                .map(|c| c.connections)
                .unwrap_or_default()
        });
        std::fs::write(path, text)?;
        if let Some(before) = before
            && let Some(description) = connection_changes(&before, &self.connections)
        {
            use crate::audit::{AlertKind, AlertSubject, AuditEvent, Outcome};
            crate::audit::emit(AuditEvent::security_alert(
                AlertKind::NetworkConfiguration,
                Outcome::Success,
                AlertSubject::config_file("connections.toml"),
                description,
            ));
        }
        Ok(())
    }

    /// Return the address string for the last-used connection, if any.
    pub fn last_address(&self) -> Option<&str> {
        self.last_connection_idx
            .and_then(|i| self.connections.get(i))
            .map(|c| c.address())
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

/// Where bulky, disposable data lives (the instance cache, plan-50), kept out
/// of [`config_dir`]: on Windows that is the *roaming* profile, and a
/// multi-GB cache there gets synced by roaming-profile setups.
///
/// `%LOCALAPPDATA%\dicom_browser\cache` on Windows,
/// `$XDG_CACHE_HOME/dicom_browser` or `~/.cache/dicom_browser` elsewhere.
pub fn cache_dir() -> PathBuf {
    #[cfg(unix)]
    {
        std::env::var("XDG_CACHE_HOME")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var("HOME")
                    .map(|h| PathBuf::from(h).join(".cache"))
                    .unwrap_or_else(|_| PathBuf::from("."))
            })
            .join("dicom_browser")
    }
    #[cfg(windows)]
    {
        std::env::var("LOCALAPPDATA")
            .map(|a| PathBuf::from(a).join("dicom_browser").join("cache"))
            .unwrap_or_else(|_| config_dir().join("cache"))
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

/// What changed between two connection lists, by name (the address for an
/// unnamed one), for the audit trail; `None` when nothing did.
fn connection_changes(before: &[Connection], after: &[Connection]) -> Option<String> {
    let key = |c: &Connection| c.name().unwrap_or(c.address()).to_owned();
    let find = |list: &[Connection], k: &str| list.iter().find(|c| key(c) == k).cloned();
    let mut added = Vec::new();
    let mut changed = Vec::new();
    for c in after {
        match find(before, &key(c)) {
            None => added.push(key(c)),
            Some(old) if old != *c => changed.push(key(c)),
            Some(_) => {}
        }
    }
    let removed: Vec<String> = before
        .iter()
        .filter(|c| find(after, &key(c)).is_none())
        .map(key)
        .collect();
    let parts: Vec<String> = [("added", added), ("changed", changed), ("removed", removed)]
        .into_iter()
        .filter(|(_, names)| !names.is_empty())
        .map(|(what, names)| format!("{what}: {}", names.join(", ")))
        .collect();
    (!parts.is_empty()).then(|| format!("Connections {}", parts.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dimse(name: &str, address: &str) -> Connection {
        let mut c = DimseConfig::new(address.to_owned());
        c.name = Some(name.to_owned());
        Connection::Dimse(c)
    }

    #[test]
    fn connection_changes_by_name() {
        let a = dimse("PACS", "PACS@pacs:104");
        let b = dimse("Lab", "LAB@lab:11112");
        let same = std::slice::from_ref(&a);
        assert_eq!(connection_changes(same, same), None);
        let a2 = dimse("PACS", "PACS@pacs2:104");
        assert_eq!(
            connection_changes(&[a.clone(), b.clone()], &[a2]).as_deref(),
            Some("Connections changed: PACS; removed: Lab")
        );
        assert_eq!(
            connection_changes(&[], &[b]).as_deref(),
            Some("Connections added: Lab")
        );
    }
}
