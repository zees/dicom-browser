use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Shared enums
// ---------------------------------------------------------------------------

/// Which pane of the split Tree View a browser tab lives in (plan-81). Every
/// tab is `Left` while the Tree View is not split.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PaneSide {
    #[default]
    Left,
    Right,
}

impl PaneSide {
    pub fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    /// The pane's name as the user sees it: `Left` is the first pane — on
    /// the left side by side, on top when stacked.
    pub fn name(self, orientation: SplitOrientation) -> &'static str {
        match (orientation, self) {
            (SplitOrientation::SideBySide, Self::Left) => "left",
            (SplitOrientation::SideBySide, Self::Right) => "right",
            (SplitOrientation::Stacked, Self::Left) => "top",
            (SplitOrientation::Stacked, Self::Right) => "bottom",
        }
    }
}

/// How the two panes of a split Tree View are arranged (plan-81).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SplitOrientation {
    /// Left | Right.
    #[default]
    SideBySide,
    /// Left on top, Right below — fits better while the Viewer is open.
    Stacked,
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

/// How instances are retrieved via DIMSE — series-level or parallel
/// instance-level, for whichever [`RetrieveMethod`] is configured. The
/// variant names (and stored values) predate C-MOVE support and say "Get";
/// they apply to C-MOVE too.
///
/// Under C-GET this selects the protocol operation for a *series* retrieval,
/// and — since plan-32 — also the association budget for **every**
/// multi-instance retrieval (RTSTRUCT reference images, KOS references, the RT
/// bundle scan, ZIP/workspace export), via `DicomBackend::retrieve_parallelism`.
///
/// Under C-MOVE the level is chosen by need (see `backend::dimse::cmove`), and
/// every C-MOVE retrieval runs up to `max_associations` in parallel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum RetrieveMode {
    /// C-GET: single SERIES-level association; batches elsewhere also run one
    /// instance at a time, honouring the same "one association" intent.
    /// C-MOVE: a whole series — opened, exported, or completely covered by a
    /// batch — is one SERIES-level move; single objects and partial series
    /// are moved instance by instance.
    #[default]
    SeriesGet,
    /// One IMAGE-level retrieval per instance, run in parallel up to
    /// `max_associations`. Applies to every batch, not just series retrieval.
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

    pub fn to_level_filter(self) -> tracing::level_filters::LevelFilter {
        use tracing::level_filters::LevelFilter;
        match self {
            LogLevel::Error => LevelFilter::ERROR,
            LogLevel::Warn => LevelFilter::WARN,
            LogLevel::Info => LevelFilter::INFO,
            LogLevel::Debug => LevelFilter::DEBUG,
            LogLevel::Trace => LevelFilter::TRACE,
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

/// How far one mouse-wheel notch scrolls the series grid view (plan-82).
/// Shift+wheel always scrolls by the other unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum GridWheelStep {
    /// One row of images per notch (default) — the grid keeps its columns.
    #[default]
    Row,
    /// One image per notch — every cell shifts by one in reading order.
    Image,
}

impl GridWheelStep {
    pub fn label(self) -> &'static str {
        match self {
            GridWheelStep::Row => "One row per notch",
            GridWheelStep::Image => "One image per notch",
        }
    }
}

/// Which view an image series opens in (plan-82). Only a plain image series
/// follows this: RTSTRUCT, SEG, KOS, dose and REG tabs carry overlays the grid
/// does not draw, so they always open in the MPR layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DefaultSeriesView {
    /// The MPR layout (default).
    #[default]
    Mpr,
    /// The stack grid ("lightbox") view.
    Grid,
}

impl DefaultSeriesView {
    pub fn label(self) -> &'static str {
        match self {
            DefaultSeriesView::Mpr => "MPR",
            DefaultSeriesView::Grid => "Stack grid",
        }
    }
}

/// How the dose grid is sampled between voxel centres — for the dose wash, the
/// point-dose readouts (cursor tooltip, markers), the DVH and the conformity
/// metrics. The 3D isodose surfaces are not affected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum DoseInterpolation {
    /// Trilinear — dose varies smoothly between voxel centres, the clinical
    /// convention (default).
    #[default]
    Linear,
    /// Nearest-neighbour — every point shows its voxel's stored value, so the
    /// dose grid's blocks and exact values stay visible.
    Nearest,
}

impl DoseInterpolation {
    pub fn label(self) -> &'static str {
        match self {
            DoseInterpolation::Linear => "Trilinear",
            DoseInterpolation::Nearest => "Nearest (no interpolation)",
        }
    }
}

/// What the MPR viewports and the 3D pane draw to convey patient orientation.
/// The anatomical edge letters (R/L/A/P/S/I) are always drawn; this only
/// controls the mannequin badge that accompanies them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OrientationMarker {
    /// Letters plus a small patient figure in the corner of each view,
    /// projected along that view's direction (default).
    #[default]
    Figure,
    /// Letters only — the pre-figure behaviour.
    LettersOnly,
}

impl OrientationMarker {
    pub fn label(self) -> &'static str {
        match self {
            OrientationMarker::Figure => "Letters + patient figure",
            OrientationMarker::LettersOnly => "Letters only",
        }
    }

    /// Whether the corner mannequin is drawn.
    pub fn shows_figure(self) -> bool {
        matches!(self, OrientationMarker::Figure)
    }
}

/// Which of the mannequin's hands carries the red tint.
///
/// The figure marks the patient's two hands with a fixed colour so the badge
/// reads as left/right at a glance, but which colour means which side is a
/// convention, not a standard: the medical reading puts red on the patient's
/// right, the nautical one (port = red, starboard = green) puts it on the
/// left. Only the two tints swap — the geometry, and therefore what the badge
/// actually says about the patient's orientation, is identical either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FigureHandColors {
    /// Red on the patient's right hand, green on the left (default).
    #[default]
    RedRight,
    /// Red on the patient's left hand, green on the right — port/starboard.
    RedLeft,
}

impl FigureHandColors {
    pub fn label(self) -> &'static str {
        match self {
            FigureHandColors::RedRight => "Red = patient's right hand",
            FigureHandColors::RedLeft => "Red = patient's left hand (nautical)",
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

/// How wide the raw-mode axial "capture slab" is — i.e. how far a recorded
/// contour plane may sit from the current slice and still be drawn. Only
/// affects the raw (no-smoothing) axial overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ContourCapture {
    /// `½·min(image slice spacing, contour plane spacing)` (default). For dense
    /// HDSS Source-Pixel-Planes stacks this shows only the nearest recorded
    /// plane; for 1:1 (BRTO) data it equals the legacy `½·slice-spacing`.
    #[default]
    Auto,
    /// Legacy behaviour: `½·image slice spacing`, independent of contour density.
    SliceSpacing,
    /// A fixed half-width in mm (see `contour_capture_mm`).
    Custom,
}

impl ContourCapture {
    pub fn label(self) -> &'static str {
        match self {
            ContourCapture::Auto => "Auto (adapt to contour spacing)",
            ContourCapture::SliceSpacing => "½ image slice spacing",
            ContourCapture::Custom => "Custom",
        }
    }
}

/// How aggressively the 3D pane smooths the skin/bone iso-surfaces. Higher =
/// smoother mesh, slightly less detail. The level is passed around as a
/// box-blur pass count, which is what it literally is for the skin envelope;
/// CT bone is never blurred (that inflates it and erases thin plates) and
/// maps the level to mesh-smoothing iterations instead.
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

    /// Number of 3×3×3 box-blur passes to apply to the volume (the smoothing
    /// level, for the surfaces that are not blurred).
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

/// How a filesystem connection watches its folder for outside changes
/// (plan-35).
///
/// `Native` uses the OS mechanism `notify` selects for the platform
/// (`ReadDirectoryChangesW`, `inotify`, `FSEvents`). Those are cheap, but they
/// only report activity the local kernel sees: a write made by *another host*
/// to an NFS/SMB mount never fires one. `Poll` re-stats the tree on a timer
/// instead, which is the fallback for a network share -- at the cost of doing
/// the expensive walk repeatedly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WatchMode {
    /// Do not watch this folder.
    Off,
    /// Platform-native change notifications.
    #[default]
    Native,
    /// Re-stat the tree every `secs` seconds.
    Poll { secs: u32 },
}

impl WatchMode {
    /// Default interval offered when the user switches to polling. High on
    /// purpose: a poll costs a full tree walk.
    pub const DEFAULT_POLL_SECS: u32 = 30;

    pub fn label(self) -> &'static str {
        match self {
            WatchMode::Off => "Off",
            WatchMode::Native => "Watch for changes (recommended)",
            WatchMode::Poll { .. } => "Poll (for network shares)",
        }
    }

    /// Variants offered in the settings dialog.
    pub fn all() -> [WatchMode; 3] {
        [
            WatchMode::Native,
            WatchMode::Poll {
                secs: Self::DEFAULT_POLL_SECS,
            },
            WatchMode::Off,
        ]
    }

    /// Compare by variant, ignoring the poll interval, so the combo box keeps
    /// showing "Poll" as selected while the user edits the number.
    pub fn same_kind(self, other: WatchMode) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}

/// Folder layout used when a filesystem connection **stores** an instance.
///
/// Reading has always been recursive, and the ZIP export has always written
/// `patient/study/series/`; the flat store was the one place that disagreed
/// (plan-34 §1.2). The hierarchy is therefore the default, including for
/// connections saved before the setting existed — `#[serde(default)]` resolves
/// a missing field to `PatientStudySeries`. Nothing on disk is migrated: files
/// already stored flat stay where they are and stay indexed, because the index
/// is keyed by full path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StoreLayout {
    /// All files directly in the connection root (the pre-0.9.7 behaviour).
    Flat,
    /// One folder per patient.
    Patient,
    /// patient / study / series — matches the ZIP export.
    #[default]
    PatientStudySeries,
}

impl StoreLayout {
    pub const ALL: [StoreLayout; 3] = [
        StoreLayout::PatientStudySeries,
        StoreLayout::Patient,
        StoreLayout::Flat,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StoreLayout::Flat => "Flat (all files in root)",
            StoreLayout::Patient => "Patient folder",
            StoreLayout::PatientStudySeries => "Patient / Study / Series folders",
        }
    }
}

/// What a connection may remember about its archive between sessions
/// (plan-46 §6.1).
///
/// **An opt-out.** Every variant below defaults to the full behaviour through
/// `#[serde(default)]`, so a `connections.toml` written before this existed
/// keeps parsing and gains the feature without being edited, and switching it
/// off restores exactly what the app did before plan-46.
///
/// Only the remote kinds carry it. A filesystem connection keeps no snapshot —
/// its own index already is one and already paints from it — so there would be
/// nothing for this to switch (plan-46 §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveCacheMode {
    /// Paint the last known patient/study tree at once, then bring it up to
    /// date with the cheapest delta this backend can answer.
    #[default]
    RememberAndUpdate,
    /// Keep no patient data on disk. The probe's own state — a feed cursor, a
    /// `_lastUpdated` instant, a capability flag — is still persisted, so
    /// change markers survive a restart; connecting is a full query.
    ///
    /// With no snapshot there is no tree to apply a delta to, so this cannot
    /// make *connecting* faster. It exists for a site that forbids PHI at rest,
    /// not as a middle ground for performance.
    ProbeStateOnly,
    /// Remember nothing at all. Every connect is a full query, as before
    /// plan-46.
    Off,
}

impl ArchiveCacheMode {
    pub const ALL: [ArchiveCacheMode; 3] = [
        ArchiveCacheMode::RememberAndUpdate,
        ArchiveCacheMode::ProbeStateOnly,
        ArchiveCacheMode::Off,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ArchiveCacheMode::RememberAndUpdate => "Show last view, then update (recommended)",
            ArchiveCacheMode::ProbeStateOnly => "Update faster, but store nothing",
            ArchiveCacheMode::Off => "Always query in full",
        }
    }

    /// Whether this mode stores the archive's patient and study rows.
    pub fn stores_snapshot(self) -> bool {
        matches!(self, ArchiveCacheMode::RememberAndUpdate)
    }

    /// Whether this mode persists a probe's own state (a feed cursor, a
    /// capability flag). True for everything but [`Off`](Self::Off) — the state
    /// is an integer, not patient data.
    pub fn stores_probe_state(self) -> bool {
        !matches!(self, ArchiveCacheMode::Off)
    }
}

/// Whether the RT bundle sweep may ask the archive for RT reference metadata
/// by instance-level query instead of retrieving each object (plan-57).
///
/// `Auto` asks, and falls back to retrieving per instance wherever the answer
/// is refused, incomplete or failed its one-off verification. `Off` never
/// asks: exactly the behaviour before plan-57, the escape hatch for an
/// archive whose answers pass verification but are wrong in a case the sample
/// missed. Only the DIMSE and DICOMweb kinds carry it; the others cannot ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RtMetadataQuery {
    #[default]
    Auto,
    Off,
}

impl RtMetadataQuery {
    pub const ALL: [RtMetadataQuery; 2] = [RtMetadataQuery::Auto, RtMetadataQuery::Off];

    pub fn is_default(&self) -> bool {
        *self == RtMetadataQuery::Auto
    }

    pub fn label(self) -> &'static str {
        match self {
            RtMetadataQuery::Auto => "Ask by query, retrieve where needed (recommended)",
            RtMetadataQuery::Off => "Always retrieve",
        }
    }
}

/// How instances travel on WADO-RS retrieve and STOW-RS store (plan-49).
/// Queries are always DICOM JSON regardless.
///
/// Chosen explicitly per connection and never switched on the user's behalf —
/// not from the capabilities document, not after a refused request. A server
/// that rejects the configured encoding fails with an error naming it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceEncoding {
    /// `application/dicom` (Part-10). Default; what every connection did before.
    #[default]
    Part10,
    /// `application/dicom+json` metadata + bulk data.
    Json,
}

impl InstanceEncoding {
    pub const ALL: [InstanceEncoding; 2] = [InstanceEncoding::Part10, InstanceEncoding::Json];

    pub fn is_default(&self) -> bool {
        *self == InstanceEncoding::Part10
    }

    pub fn label(self) -> &'static str {
        match self {
            InstanceEncoding::Part10 => "Binary (application/dicom)",
            InstanceEncoding::Json => "JSON + bulk data (application/dicom+json)",
        }
    }

    /// The media type that carries the instance's attributes.
    pub fn media_type(self) -> &'static str {
        match self {
            InstanceEncoding::Part10 => "application/dicom",
            InstanceEncoding::Json => "application/dicom+json",
        }
    }
}

#[cfg(test)]
mod pane_name_tests {
    use super::{PaneSide, SplitOrientation};

    /// A stacked split has no left or right pane: the menu entry that moves
    /// a tab must say top / bottom there.
    #[test]
    fn panes_are_named_by_the_split_orientation() {
        let side = SplitOrientation::SideBySide;
        let stacked = SplitOrientation::Stacked;
        assert_eq!(PaneSide::Left.name(side), "left");
        assert_eq!(PaneSide::Right.name(side), "right");
        assert_eq!(PaneSide::Left.name(stacked), "top");
        assert_eq!(PaneSide::Right.name(stacked), "bottom");
    }
}
