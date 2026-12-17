use serde::{Deserialize, Serialize};

use super::enums::{
    CFindCharacterSet, ContourCapture, ContourDisplay, DefaultSeriesView, DoseInterpolation,
    FigureHandColors, GridWheelStep, ImageInterpolation, IsoSurfaceSmoothing, LogLevel,
    OrientationMarker, StoreLayout, TabBarPosition,
};
use super::settings_path;
use crate::model::OverviewViewMode;
use crate::model::timeline::Density;

// ---------------------------------------------------------------------------
// AppSettings (app-wide settings → settings.toml)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub log_level: LogLevel,
    #[serde(default)]
    pub image_interpolation: ImageInterpolation,
    /// Sampling of the dose grid for the dose wash and point-dose readouts.
    /// Nearest shows each voxel's stored value for exact evaluation.
    #[serde(default)]
    pub dose_interpolation: DoseInterpolation,
    /// Whether the MPR viewports and the 3D pane draw the patient-orientation
    /// figure alongside the anatomical edge letters. The letters are always
    /// drawn; this only controls the mannequin badge.
    #[serde(default)]
    pub orientation_marker: OrientationMarker,
    /// Which hand of the orientation figure is tinted red — the medical
    /// convention (red on the patient's right, default) or the nautical one
    /// (red on the left). Purely a colour swap; the figure's geometry, and so
    /// what it says about the patient's orientation, does not change.
    #[serde(default)]
    pub figure_hand_colors: FigureHandColors,
    /// Whether the MPR viewports show a small readout box following the cursor
    /// with the patient coordinate, the image value, and — when a dose overlay
    /// is loaded — the dose at that point. A right-button double-click inside a
    /// viewport toggles it for that viewer without touching this default.
    #[serde(default)]
    pub show_value_tooltip: bool,
    /// Fill a gap left by a missing instance with a copy of the slice below
    /// it, but only where the gap is exactly one slice wide — a wider hole
    /// would mean inventing anatomy that was never acquired, so it stays
    /// blank. Off by default. Read when a volume is built, so it applies to
    /// series opened after the change, not to ones already on screen.
    #[serde(default)]
    pub fill_single_slice_gaps: bool,
    /// Mouse-wheel step of the series grid view (plan-82).
    #[serde(default)]
    pub grid_wheel_step: GridWheelStep,
    /// View an image series opens in: MPR layout or stack grid (plan-82).
    /// Applies to series opened after the change.
    #[serde(default)]
    pub default_series_view: DefaultSeriesView,
    #[serde(default)]
    pub contour_display: ContourDisplay,
    /// Show small filled dots at contour vertices (axial) / computed crossings
    /// (coronal / sagittal) when `contour_display == Raw`. Hovering a dot
    /// shows its patient-mm coordinates.
    #[serde(default)]
    pub show_contour_vertices: bool,
    /// Raw-mode axial capture range — how far a recorded contour plane may sit
    /// from the current slice and still be drawn.
    #[serde(default)]
    pub contour_capture: ContourCapture,
    /// Fixed capture half-width (mm), used when `contour_capture == Custom`.
    #[serde(default = "default_contour_capture_mm")]
    pub contour_capture_mm: f32,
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
    /// Whether the 3D pane attempts an experimental bone surface on MR
    /// volumes. Off by default, and deliberately: on MR the skull is a signal
    /// void rather than a signal, so the estimate is a plausibility rendering
    /// and not a segmentation — good on near-isotropic head MR, poor at 4-5 mm
    /// slice spacing, wrong over the face and skull base, and never attempted
    /// outside the head. Unlike `show_bone_surface`, which only hides a mesh
    /// that already exists, this one forces a rebuild: the mesh is not
    /// extracted at all until it is switched on.
    #[serde(default)]
    pub mr_bone_surface: bool,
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
    /// How long (seconds) a top-level patient/study query may run before the UI
    /// checks back with the user. A slow query is never cancelled behind the
    /// user's back — the browser tab asks whether to keep waiting, and only the
    /// user's "Stop" ends it. The interval doubles after each "keep waiting", so
    /// a genuinely long scan does not nag. Applies to every backend; `0` never
    /// asks. Read under its former name (`query_timeout_secs`) for configs
    /// written before the check-in behaviour replaced the hard timeout.
    #[serde(default = "default_query_checkin_secs", alias = "query_timeout_secs")]
    pub query_checkin_secs: u64,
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
    /// Attribute viewer / tree view text colours.
    #[serde(default)]
    pub text_colors: TextColors,
    /// Most-recently saved/loaded workspaces, newest first. Powers the
    /// File → Recent Workspaces menu.
    #[serde(default)]
    pub recent_workspaces: Vec<RecentWorkspace>,
    /// Longest edge of a Series Overview thumbnail, in pixels. Larger looks
    /// better and costs cache space; changing it does not invalidate
    /// thumbnails already stored at another size.
    #[serde(default = "default_series_preview_thumb_px")]
    pub series_preview_thumb_px: u32,
    /// How many series are fetched at once for the Series Overview. DIMSE
    /// connections additionally self-limit to their `max_associations`, so
    /// this is an upper bound rather than a guarantee.
    #[serde(default = "default_series_preview_parallel")]
    pub series_preview_parallel: usize,
    /// Cap on the preview thumbnail cache, in megabytes. Enforced by evicting
    /// least-recently-used rows at startup.
    #[serde(default = "default_series_preview_cache_mb")]
    pub series_preview_cache_mb: u64,
    /// The view a Series Overview opens in. Read when a patient overview is
    /// opened; the header's view combo changes the open tab only.
    #[serde(default)]
    pub series_overview_view: OverviewViewMode,
    /// How much each study shows in the Series Overview's timeline view when
    /// a patient overview is opened; the header's density combo changes the
    /// open tab only.
    #[serde(default)]
    pub timeline_density: Density,
    /// Site-wide master switch for the archive tree cache (plan-46).
    ///
    /// The per-connection `archive_cache` field is the per-archive refinement;
    /// this is the site-wide "no" and always wins. Turning it off **deletes**
    /// what is stored rather than merely stopping new writes.
    #[serde(default = "default_archive_tree_cache")]
    pub archive_tree_cache: bool,
    /// Show the list of changes before the attribute editor writes a file
    /// (plan-55 §7.1).
    #[serde(default = "default_review_attribute_saves")]
    pub review_attribute_saves: bool,
    /// Cap on the archive tree cache, in megabytes. Enforced by evicting whole
    /// snapshots least-recently-used first, at startup.
    #[serde(default = "default_archive_tree_cache_mb")]
    pub archive_tree_cache_mb: u64,
    /// How long a stored snapshot may go without a **full** sweep before one is
    /// run at connect regardless of what a probe says (plan-46 §4.6).
    ///
    /// No probe is exact — a census sees additions and deletions but not
    /// in-place edits, a feed only reports what its server logs — so an archive
    /// that is only ever probed still gets re-grounded on this schedule, in the
    /// background, under a painted tree.
    #[serde(default = "default_archive_tree_max_age_hours")]
    pub archive_tree_max_age_hours: u64,
    /// Master switch for the local instance cache (plan-50). Off by default.
    /// Turning it off deletes what is stored. Only connections that opt in
    /// themselves are cached even while it is on.
    #[serde(default)]
    pub instance_cache: bool,
    /// Size limit of the instance cache, in GB.
    #[serde(default = "default_instance_cache_gb")]
    pub instance_cache_gb: u32,
    /// Entries not accessed for this many days are deleted (1–365).
    #[serde(default = "default_instance_cache_retention_days")]
    pub instance_cache_retention_days: u32,
    /// Cache location; `None` = [`config::cache_dir`](super::cache_dir).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_cache_dir: Option<String>,
    /// Folder layout used by the tree's "Download…" action (plan-42). Kept
    /// separate from a filesystem *connection*'s `store_layout`: a download
    /// target is picked ad hoc and is usually not a saved connection at all, so
    /// this setting always wins for a download (plan-42 §3.3).
    #[serde(default)]
    pub download_store_layout: StoreLayout,
    /// Folder the download picker opens in — the last one downloaded to. Not
    /// exposed in the settings UI; purely the picker's starting point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_dir: Option<std::path::PathBuf>,
    /// Ask before a drag-and-drop copy into a *folder* connection (plan-81
    /// §5.3). Turned off by the confirmation's "Don't ask again for folder
    /// targets"; a remote target always asks.
    #[serde(default = "default_confirm_folder_drops")]
    pub confirm_folder_drops: bool,
    /// Last-used DICOM Trace live-capture settings (plan-65 §6.4). Not in
    /// the settings UI; the capture toolbar remembers them.
    #[serde(default)]
    pub trace_live: TraceLiveSettings,
    /// IHE ATNA: audit trail and node authentication (plan-70).
    #[serde(default)]
    pub atna: super::AtnaSettings,
    /// Optional OTLP export of diagnostics (plan-86).
    #[serde(default)]
    pub telemetry: super::TelemetrySettings,
}

/// The fields of the DICOM Trace live-capture toolbar.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TraceLiveSettings {
    /// libpcap device name.
    #[serde(default)]
    pub interface: String,
    #[serde(default)]
    pub host_a: String,
    #[serde(default)]
    pub host_b: String,
    /// `None`: the default DICOM ports plus the configured connections'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<String>,
    /// A hand-edited BPF expression replacing the generated one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_filter: Option<String>,
}

/// One entry in the File → Recent Workspaces list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentWorkspace {
    /// Absolute path to the workspace JSON file.
    pub path: String,
    /// Workspace name (for the menu label).
    pub name: String,
    /// RFC 3339 save timestamp (shown as a tooltip / secondary label).
    #[serde(default)]
    pub saved: String,
}

impl AppSettings {
    /// Record a workspace at the front of the recent list (de-duplicated by
    /// path), capped at a small maximum.
    pub fn record_recent_workspace(&mut self, entry: RecentWorkspace) {
        const MAX_RECENT: usize = 10;
        self.recent_workspaces.retain(|w| w.path != entry.path);
        self.recent_workspaces.insert(0, entry);
        self.recent_workspaces.truncate(MAX_RECENT);
    }
}

fn default_webhook_bind_port() -> u16 {
    9090
}

/// A user-editable rule mapping a set of DICOM VRs to a colour, used to
/// colourize attribute *values* by type. First match wins.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VrColorRule {
    pub description: String,
    /// VR codes this rule applies to, upper-case, e.g. `["DS", "IS", …]`.
    pub vrs: Vec<String>,
    pub color: [u8; 3],
}

/// Text colour settings for the attribute viewer and the patient/study/series
/// tree. `None` on either default means "use the egui theme colour".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextColors {
    #[serde(default)]
    pub attribute_default: Option<[u8; 3]>,
    #[serde(default)]
    pub tree_default: Option<[u8; 3]>,
    /// Master switch for the per-VR table.
    #[serde(default)]
    pub colorize_values: bool,
    #[serde(default = "default_vr_rules")]
    pub vr_rules: Vec<VrColorRule>,
}

impl Default for TextColors {
    fn default() -> Self {
        Self {
            attribute_default: None,
            tree_default: None,
            colorize_values: false,
            vr_rules: default_vr_rules(),
        }
    }
}

/// VS Code Dark+ inspired default palette, keyed by VR category.
fn default_vr_rules() -> Vec<VrColorRule> {
    fn vrs(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }
    vec![
        VrColorRule {
            description: "Strings".to_owned(),
            vrs: vrs(&["AE", "AS", "CS", "LO", "LT", "SH", "ST", "UC", "UR", "UT"]),
            color: [0xCE, 0x91, 0x78],
        },
        VrColorRule {
            description: "Numbers".to_owned(),
            vrs: vrs(&["DS", "IS", "FL", "FD", "SL", "SS", "SV", "UL", "US", "UV"]),
            color: [0xB5, 0xCE, 0xA8],
        },
        VrColorRule {
            description: "UIDs".to_owned(),
            vrs: vrs(&["UI"]),
            color: [0x4E, 0xC9, 0xB0],
        },
        VrColorRule {
            description: "Persons".to_owned(),
            vrs: vrs(&["PN"]),
            color: [0xDC, 0xDC, 0xAA],
        },
        VrColorRule {
            description: "Dates & Times".to_owned(),
            vrs: vrs(&["DA", "DT", "TM"]),
            color: [0x56, 0x9C, 0xD6],
        },
        VrColorRule {
            description: "Binary Data".to_owned(),
            vrs: vrs(&["OB", "OD", "OF", "OL", "OV", "OW", "UN"]),
            color: [0x80, 0x80, 0x80],
        },
    ]
}

fn default_show_bone_surface() -> bool {
    true
}

fn default_contour_capture_mm() -> f32 {
    1.0
}

fn default_query_checkin_secs() -> u64 {
    10
}

fn default_series_preview_thumb_px() -> u32 {
    128
}

fn default_series_preview_parallel() -> usize {
    4
}

fn default_series_preview_cache_mb() -> u64 {
    512
}

/// Default-on, with the disclosure in Settings: the alternative is that the
/// feature effectively does not exist for anyone who never opens Settings.
/// A site that forbids patient data at rest turns it off here, or per
/// connection (plan-46 §8).
fn default_archive_tree_cache() -> bool {
    true
}

fn default_review_attribute_saves() -> bool {
    true
}

fn default_confirm_folder_drops() -> bool {
    true
}

fn default_archive_tree_cache_mb() -> u64 {
    crate::archive_tree_cache::DEFAULT_MAX_BYTES / (1024 * 1024)
}

fn default_archive_tree_max_age_hours() -> u64 {
    24
}

fn default_instance_cache_gb() -> u32 {
    crate::instance_cache::DEFAULT_GB
}

fn default_instance_cache_retention_days() -> u32 {
    crate::instance_cache::DEFAULT_RETENTION_DAYS
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            log_level: LogLevel::default(),
            image_interpolation: ImageInterpolation::default(),
            dose_interpolation: DoseInterpolation::default(),
            orientation_marker: OrientationMarker::default(),
            figure_hand_colors: FigureHandColors::default(),
            show_value_tooltip: false,
            fill_single_slice_gaps: false,
            grid_wheel_step: GridWheelStep::default(),
            default_series_view: DefaultSeriesView::default(),
            contour_display: ContourDisplay::default(),
            show_contour_vertices: false,
            contour_capture: ContourCapture::default(),
            contour_capture_mm: default_contour_capture_mm(),
            iso_smoothing: IsoSurfaceSmoothing::default(),
            show_bone_surface: default_show_bone_surface(),
            mr_bone_surface: false,
            disable_splash: false,
            tab_bar_position: TabBarPosition::default(),
            cfind_charset: CFindCharacterSet::default(),
            query_checkin_secs: default_query_checkin_secs(),
            client_id: String::new(),
            webhook_bind_port: default_webhook_bind_port(),
            text_colors: TextColors::default(),
            recent_workspaces: Vec::new(),
            series_preview_thumb_px: default_series_preview_thumb_px(),
            series_preview_parallel: default_series_preview_parallel(),
            series_preview_cache_mb: default_series_preview_cache_mb(),
            series_overview_view: OverviewViewMode::default(),
            timeline_density: Density::default(),
            archive_tree_cache: default_archive_tree_cache(),
            review_attribute_saves: default_review_attribute_saves(),
            archive_tree_cache_mb: default_archive_tree_cache_mb(),
            archive_tree_max_age_hours: default_archive_tree_max_age_hours(),
            instance_cache: false,
            instance_cache_gb: default_instance_cache_gb(),
            instance_cache_retention_days: default_instance_cache_retention_days(),
            instance_cache_dir: None,
            download_store_layout: StoreLayout::default(),
            download_dir: None,
            confirm_folder_drops: default_confirm_folder_drops(),
            trace_live: TraceLiveSettings::default(),
            atna: super::AtnaSettings::default(),
            telemetry: super::TelemetrySettings::default(),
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

    /// Persist `dir` as the folder the download picker should open in next
    /// time. Loads and re-saves the settings file so a download does not have
    /// to hold an `AppSettings` of its own; every other field is left as it is
    /// on disk.
    pub fn remember_download_dir(dir: &std::path::Path) {
        let mut s = Self::load_or_default();
        if s.download_dir.as_deref() == Some(dir) {
            return;
        }
        s.download_dir = Some(dir.to_path_buf());
        if let Err(e) = s.save() {
            log::warn!("could not remember download folder: {e}");
        }
    }

    /// Stop asking before drag-and-drop copies into folder connections.
    pub fn stop_confirming_folder_drops() {
        let mut s = Self::load_or_default();
        if !s.confirm_folder_drops {
            return;
        }
        s.confirm_folder_drops = false;
        if let Err(e) = s.save() {
            log::warn!("could not save the drop confirmation setting: {e}");
        }
    }

    /// Persist the live-capture toolbar fields, leaving everything else as
    /// it is on disk.
    pub fn remember_trace_live(live: &TraceLiveSettings) {
        let mut s = Self::load_or_default();
        if s.trace_live == *live {
            return;
        }
        s.trace_live = live.clone();
        if let Err(e) = s.save() {
            log::warn!("could not remember the live-capture settings: {e}");
        }
    }

    /// Where the download folder picker should start: the last folder
    /// downloaded to, if it still exists.
    pub fn download_start_dir(&self) -> Option<std::path::PathBuf> {
        self.download_dir.as_ref().filter(|d| d.is_dir()).cloned()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_colors_round_trips_through_toml() {
        let mut s = AppSettings::default();
        s.text_colors.attribute_default = Some([0xD4, 0xD4, 0xD4]);
        s.text_colors.colorize_values = true;

        let text = toml::to_string_pretty(&s).expect("serialize");
        let back: AppSettings = toml::from_str(&text).expect("deserialize");

        assert_eq!(back.text_colors.attribute_default, Some([0xD4, 0xD4, 0xD4]));
        assert!(back.text_colors.colorize_values);
        assert_eq!(
            back.text_colors.vr_rules.len(),
            s.text_colors.vr_rules.len()
        );
    }

    #[test]
    fn settings_without_text_colors_section_still_parses() {
        let toml_str = "log_level = \"info\"\n";
        let s: AppSettings = toml::from_str(toml_str).expect("deserialize");
        assert_eq!(s.text_colors.attribute_default, None);
        assert_eq!(s.text_colors.tree_default, None);
        assert!(!s.text_colors.colorize_values);
        assert_eq!(s.text_colors.vr_rules.len(), 6);
    }

    #[test]
    fn show_value_tooltip_round_trips_and_defaults_off() {
        let s = AppSettings {
            show_value_tooltip: true,
            ..AppSettings::default()
        };
        let text = toml::to_string_pretty(&s).expect("serialize");
        let back: AppSettings = toml::from_str(&text).expect("deserialize");
        assert!(back.show_value_tooltip);

        // A settings file predating the key leaves the readout off.
        let old: AppSettings = toml::from_str("log_level = \"info\"\n").expect("deserialize");
        assert!(!old.show_value_tooltip);
    }

    #[test]
    fn fill_single_slice_gaps_round_trips_and_defaults_off() {
        let s = AppSettings {
            fill_single_slice_gaps: true,
            ..AppSettings::default()
        };
        let text = toml::to_string_pretty(&s).expect("serialize");
        let back: AppSettings = toml::from_str(&text).expect("deserialize");
        assert!(back.fill_single_slice_gaps);

        // A settings file predating the key leaves gaps blank, which is the
        // reconstruction that does not invent slices.
        let old: AppSettings = toml::from_str(
            "log_level = \"info\"
",
        )
        .expect("deserialize");
        assert!(!old.fill_single_slice_gaps);
    }

    #[test]
    fn default_series_view_round_trips_and_defaults_to_mpr() {
        let s = AppSettings {
            default_series_view: DefaultSeriesView::Grid,
            ..AppSettings::default()
        };
        let text = toml::to_string_pretty(&s).expect("serialize");
        let back: AppSettings = toml::from_str(&text).expect("deserialize");
        assert_eq!(back.default_series_view, DefaultSeriesView::Grid);

        let old: AppSettings = toml::from_str("log_level = \"info\"\n").expect("deserialize");
        assert_eq!(old.default_series_view, DefaultSeriesView::Mpr);
    }

    #[test]
    fn contour_capture_round_trips_and_defaults() {
        let s = AppSettings {
            contour_capture: ContourCapture::Custom,
            contour_capture_mm: 2.5,
            ..AppSettings::default()
        };

        let text = toml::to_string_pretty(&s).expect("serialize");
        let back: AppSettings = toml::from_str(&text).expect("deserialize");
        assert_eq!(back.contour_capture, ContourCapture::Custom);
        assert_eq!(back.contour_capture_mm, 2.5);

        // A settings file predating these keys defaults to Auto / 1.0 mm.
        let old: AppSettings = toml::from_str("log_level = \"info\"\n").expect("deserialize");
        assert_eq!(old.contour_capture, ContourCapture::Auto);
        assert_eq!(old.contour_capture_mm, 1.0);
    }
}
