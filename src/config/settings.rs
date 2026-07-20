use serde::{Deserialize, Serialize};

use super::enums::{
    CFindCharacterSet, ContourDisplay, ImageInterpolation, IsoSurfaceSmoothing, LogLevel,
    TabBarPosition,
};
use super::settings_path;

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
