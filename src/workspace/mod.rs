//! Workspace persistence.
//!
//! A **workspace** captures the current session — which archives are connected,
//! which viewer tabs are open, and each viewer's settings — as a small JSON
//! "recipe" that can be restored later. It is deliberately *not* a data dump:
//! the heavy state (decoded volumes, structure masks, meshes) is re-derived on
//! load by replaying the normal tab-open paths from the stored UIDs. Only the
//! identity (connection + UIDs) and lightweight view settings are serialized.
//!
//! One workspace = one JSON file under `config_dir()/workspaces/`. A short
//! recent-list lives in `AppSettings` so the "Recent Workspaces" menu needs no
//! directory scan.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{
    Connection, ContourCapture, ContourDisplay, DoseInterpolation, ImageInterpolation,
    IsoSurfaceSmoothing, OrientationMarker,
};

/// Current on-disk workspace schema version. Bumped only on a breaking change;
/// unknown-but-newer files are rejected with a clear error rather than parsed
/// into a half-populated state.
pub const WORKSPACE_SCHEMA_VERSION: u32 = 1;

/// A saved session: header metadata + the connections and tab recipes needed to
/// reconstruct it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    /// Schema version (see [`WORKSPACE_SCHEMA_VERSION`]).
    pub schema: u32,
    /// User-facing name.
    pub name: String,
    /// Optional free-text description.
    #[serde(default)]
    pub description: Option<String>,
    /// When the workspace was saved (RFC 3339, local offset).
    pub saved: String,
    /// App version that wrote the file (informational).
    #[serde(default)]
    pub app_version: String,
    /// Every archive that had a browser tab open, in tab order. Restored as
    /// browser tabs; tab recipes reference their archive by `address`.
    #[serde(default)]
    pub connections: Vec<Connection>,
    /// Open viewer tabs, in tab order.
    #[serde(default)]
    pub tabs: Vec<TabRecipe>,
    /// Index of the focused viewer tab within `tabs`, if any.
    #[serde(default)]
    pub active_tab: Option<usize>,
    /// Whether the browser / viewer panes were visible.
    #[serde(default = "default_true")]
    pub show_browser: bool,
    #[serde(default = "default_true")]
    pub show_viewer: bool,
}

fn default_true() -> bool {
    true
}

fn default_isodose_alpha() -> f32 {
    crate::ui::mpr_viewer::DEFAULT_ISODOSE_ALPHA
}

impl Workspace {
    /// Build a header with the current timestamp and app version. Callers fill
    /// in `connections`/`tabs`.
    pub fn new_header(name: String, description: Option<String>) -> Self {
        Self {
            schema: WORKSPACE_SCHEMA_VERSION,
            name,
            description: description.filter(|d| !d.trim().is_empty()),
            saved: chrono::Local::now().to_rfc3339(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            connections: Vec::new(),
            tabs: Vec::new(),
            active_tab: None,
            show_browser: true,
            show_viewer: true,
        }
    }
}

/// The kind of viewer tab, which selects the open-path to replay on load. All
/// the specialized MPR viewers are distinct kinds here even though they map to
/// the same `TabContent::Mpr` variant at runtime (they are disambiguated by a
/// prefixed dedup key on the live tab).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabKind {
    /// Plain image series MPR.
    Series,
    /// RTSTRUCT overlaid on its referenced series.
    Rtstruct,
    /// SEG overlaid on its referenced series.
    Seg,
    /// KOS key-object selection.
    Kos,
    /// RT Dose.
    RtDose,
    /// Spatial registration (secondary volume co-registered onto a primary).
    Reg,
    /// Attribute (tag) editor/viewer for a single instance.
    Attribute,
    /// Structured Report viewer.
    Sr,
    /// Dose-reference (RT Plan prescription) viewer.
    DoseRef,
    /// FHIR ImagingStudy resource viewer.
    FhirResource,
    /// Two-instance diff. Uses `TabRecipe::diff` rather than the single-object
    /// UID fields.
    Diff,
}

/// One side of a saved diff — either an archive-backed instance (re-fetched from
/// its connection) or a loose DICOM file (re-opened by path if it still exists).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum DiffSideRecipe {
    Remote {
        /// Address of the archive this side was fetched from.
        connection_address: String,
        study_uid: String,
        series_uid: String,
        sop_uid: String,
        sop_class_uid: String,
        #[serde(default)]
        label: String,
    },
    Local {
        /// Absolute path to the file on disk.
        path: String,
        #[serde(default)]
        sop_uid: String,
        #[serde(default)]
        label: String,
    },
}

/// A saved diff of two instances (each remote or a local file).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffRecipe {
    pub left: DiffSideRecipe,
    pub right: DiffSideRecipe,
}

/// Everything needed to re-open one viewer tab: which archive, what kind, the
/// identifying UIDs, and (for MPR-backed kinds) the captured view settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TabRecipe {
    /// Address of the archive this tab was opened against — the stable key back
    /// to a `Connection` in `Workspace::connections`.
    pub connection_address: String,
    pub kind: TabKind,
    #[serde(default)]
    pub study_uid: Option<String>,
    #[serde(default)]
    pub series_uid: Option<String>,
    #[serde(default)]
    pub sop_uid: Option<String>,
    #[serde(default)]
    pub sop_class_uid: Option<String>,
    /// Registration SOP UID, when this tab was opened from a REG instance.
    #[serde(default)]
    pub reg_sop_uid: Option<String>,
    /// Tab-strip label (restored verbatim so labels survive even if re-derivation
    /// would differ).
    #[serde(default)]
    pub label: String,
    /// Captured MPR view settings, for MPR-backed kinds.
    #[serde(default)]
    pub mpr: Option<MprState>,
    /// The two sides, for `TabKind::Diff`.
    #[serde(default)]
    pub diff: Option<DiffRecipe>,
    /// Demographics of the patient this tab was filed under, so a restored tab
    /// lands in the right Viewer patient tab without waiting for its object to
    /// stream back in. `None` for tabs that belong to no single patient.
    #[serde(default)]
    pub patient: Option<PatientRecipe>,
    /// An `Attribute` tab that was shown as the PDF preview (plan-63). Saved
    /// this way rather than as a kind of its own: a build that predates the
    /// preview rejects an unknown kind — and with it the whole workspace —
    /// but ignores an unknown field, and opens the attribute tab instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pdf_preview: bool,
    /// A `Series` tab that was shown in the RT Image set viewer (plan-87),
    /// with that viewer's state. Saved as a field, not as a kind of its own,
    /// for the reason given at `pdf_preview`: an older build then opens the
    /// series in the MPR instead of rejecting the whole workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rt_images: Option<crate::ui::rt_image_viewer::RtImagesState>,
}

/// Saved patient demographics of a viewer tab (see `TabRecipe::patient`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PatientRecipe {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Raw DICOM date string (YYYYMMDD).
    #[serde(default)]
    pub birth_date: String,
    #[serde(default)]
    pub sex: String,
}

/// Serializable snapshot of an [`crate::ui::mpr_viewer::MprViewer`]'s
/// user-adjustable settings. Deliberately excludes all derived/cached data
/// (volume, masks, meshes, textures). Every field is `#[serde(default)]` so the
/// format is forward/backward compatible as settings are added.
///
/// Structure settings are keyed by `(source_key, name)` — never by array index,
/// which is not stable across a fresh load (see the "Structure index i is
/// identity" invariant in `CLAUDE.md`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MprState {
    #[serde(default)]
    pub window_center: f64,
    #[serde(default)]
    pub window_width: f64,
    /// Crosshair position in fractional voxel space `[x, y, z]`.
    #[serde(default)]
    pub cursor: [f32; 3],
    #[serde(default)]
    pub zoom: f32,
    /// Which quadrant is maximized: `"axial" | "coronal" | "sagittal" | "info"`,
    /// or `None` for the 2×2 layout.
    #[serde(default)]
    pub maximized_quadrant: Option<String>,
    /// Active info-pane tab: `"roi" | "dose" | "markers" | "registration" |
    /// "dvh" | "mlc" | "three_d"`.
    #[serde(default)]
    pub active_info_pane: Option<String>,

    // Display toggles (share the config enum types directly).
    #[serde(default)]
    pub image_interpolation: ImageInterpolation,
    #[serde(default)]
    pub dose_interpolation: DoseInterpolation,
    #[serde(default)]
    pub orientation_marker: OrientationMarker,
    #[serde(default)]
    pub contour_display: ContourDisplay,
    #[serde(default)]
    pub show_contour_vertices: bool,
    #[serde(default)]
    pub contour_capture: ContourCapture,
    #[serde(default)]
    pub contour_capture_mm: f32,
    #[serde(default)]
    pub iso_smoothing: IsoSurfaceSmoothing,
    #[serde(default)]
    pub show_bone_surface: bool,
    #[serde(default)]
    pub mr_bone_surface: bool,
    #[serde(default)]
    pub show_skin_surface: bool,
    #[serde(default)]
    pub show_treatment_beams: bool,
    #[serde(default)]
    pub show_setup_beams: bool,
    #[serde(default)]
    pub show_isodose_surfaces: bool,
    /// Needs its own default: a plain `#[serde(default)]` would restore 0.0
    /// (fully invisible shells) for workspaces written before this existed.
    #[serde(default = "default_isodose_alpha")]
    pub isodose_alpha: f32,
    #[serde(default)]
    pub dvh_sort_alphabetical: bool,
    #[serde(default)]
    pub dvh_dose_axis_gy: bool,

    /// Label of the selected alternate base image set, if not the native one.
    #[serde(default)]
    pub selected_base_label: Option<String>,
    /// Series UID of the registered image set shown behind an RT bundle
    /// (plan-52). Re-selected once the bundle's candidate list contains it.
    #[serde(default)]
    pub selected_base_series_uid: Option<String>,
    /// Per-dose-object visibility (parallel to the viewer's dose `available`).
    #[serde(default)]
    pub dose_shown: Option<Vec<bool>>,

    /// Registration overlay blend/visibility (only meaningful for REG tabs).
    #[serde(default)]
    pub reg_blend: Option<f32>,
    #[serde(default)]
    pub reg_show_primary: Option<bool>,
    #[serde(default)]
    pub reg_show_secondary: Option<bool>,
    /// Secondary (overlay) window center/width; `None` when no overlay was loaded.
    #[serde(default)]
    pub reg_secondary_wc: Option<f64>,
    #[serde(default)]
    pub reg_secondary_ww: Option<f64>,
    /// Right-drag windowing drives the secondary window instead of the primary.
    #[serde(default)]
    pub reg_drag_secondary: Option<bool>,
    /// Registration edit mode (left-drag moves the secondary image set).
    #[serde(default)]
    pub reg_edit_mode: Option<bool>,
    /// The user's rigid edit of the registration as a row-major 4×4 in patient
    /// LPS mm, applied on top of the matrix the REG object carried. `None` when
    /// the registration was not edited.
    #[serde(default)]
    pub reg_adjustment: Option<[[f64; 4]; 4]>,
    /// Display the registration as loaded while keeping the edit, to compare
    /// the two.
    #[serde(default)]
    pub reg_show_original: Option<bool>,

    #[serde(default)]
    pub bev: Option<BevCamera>,
    #[serde(default)]
    pub three_d: Option<ThreeDCamera>,

    /// Per-structure settings, keyed by stable identity.
    #[serde(default)]
    pub structures: Vec<StructureSetting>,
    #[serde(default)]
    pub markers: Vec<MarkerDto>,
    #[serde(default)]
    pub geometry: Vec<GeometryDto>,

    /// Series grid view (plan-82): `"grid"` when the tab showed the image
    /// grid instead of the MPR layout; `None` for the MPR layout.
    #[serde(default)]
    pub view_mode: Option<String>,
    /// Grid size, `"3x3"` or `"4x3"` (columns × rows).
    #[serde(default)]
    pub grid_layout: Option<String>,
    /// Grid order reversed from the default (superior / anterior / right first).
    #[serde(default)]
    pub grid_reversed: bool,
    /// SOP Instance UID of the image in the grid's upper-left cell — by
    /// identity, since an index shifts when a reload gains or loses instances.
    #[serde(default)]
    pub grid_first_sop_uid: Option<String>,
    /// Grid zoom on top of fit-to-cell; `None` = fit (1.0).
    #[serde(default)]
    pub grid_zoom: Option<f32>,
    /// Grid pan: image-centre offset from the cell centre, image mm (screen
    /// x right, y down); `None` = centred.
    #[serde(default)]
    pub grid_pan_mm: Option<[f32; 2]>,
    /// Grid cells draw the structure contours.
    #[serde(default)]
    pub grid_show_contours: bool,
    /// Grid cells draw the dose wash.
    #[serde(default)]
    pub grid_show_dose: bool,
}

/// Beam selection and MLC-view parameters.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BevCamera {
    #[serde(default)]
    pub active_beam: usize,
    #[serde(default)]
    pub active_control_point: usize,
    #[serde(default)]
    pub window_center: f64,
    #[serde(default)]
    pub window_width: f64,
    #[serde(default)]
    pub mlc_view_zoom: f32,
    /// MLC view: every leaf drawn at full length rather than only the moving
    /// ones. Additive, so a workspace written before it restores the default.
    #[serde(default)]
    pub mlc_full_leaves: bool,
    /// MLC view: ROI shadows on the isocenter plane instead of the
    /// reconstructed image behind the aperture.
    #[serde(default)]
    pub mlc_roi_projection: bool,
}

/// 3D-view orbit camera.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThreeDCamera {
    #[serde(default)]
    pub azimuth_deg: f32,
    #[serde(default)]
    pub elevation_deg: f32,
    #[serde(default)]
    pub radius: f32,
    #[serde(default)]
    pub target: [f32; 3],
}

/// Per-structure settings keyed by stable identity `(source_key, name)`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StructureSetting {
    /// `Structure3D.source.key` — RTSTRUCT SOP UID or SEG Series UID.
    pub source_key: String,
    /// ROI / segment name.
    pub name: String,
    #[serde(default)]
    pub visible: bool,
    /// Structure color as `[r, g, b, a]`.
    #[serde(default)]
    pub color: [u8; 4],
    /// Whether this structure is selected for DVH.
    #[serde(default)]
    pub dvh_selected: bool,
    /// Whether the user manually toggled visibility (so restore is honored over
    /// auto-activation).
    #[serde(default)]
    pub visibility_touched: bool,
}

/// A user-placed point marker (isocenter markers are re-derived from the plan
/// and are not persisted).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MarkerDto {
    /// Position in patient mm `[x, y, z]`.
    pub pos_mm: [f32; 3],
    /// User-editable label; absent in workspaces saved before labels existed.
    #[serde(default)]
    pub label: String,
}

/// A measurement item: a distance (2 points) or an angle (3 points).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GeometryDto {
    Distance {
        p1: [f32; 3],
        p2: [f32; 3],
    },
    Angle {
        arm1: [f32; 3],
        apex: [f32; 3],
        arm2: [f32; 3],
    },
}

// ---------------------------------------------------------------------------
// File IO
// ---------------------------------------------------------------------------

/// Directory holding workspace JSON files (`config_dir()/workspaces`).
pub fn workspaces_dir() -> PathBuf {
    crate::config::config_dir().join("workspaces")
}

/// Turn a workspace name into a filesystem-safe file stem.
pub fn slugify(name: &str) -> String {
    let mut slug: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    // Collapse runs of '-' and trim leading/trailing separators.
    while slug.contains("--") {
        slug = slug.replace("--", "-");
    }
    let slug = slug.trim_matches('-').to_owned();
    if slug.is_empty() {
        "workspace".to_owned()
    } else {
        slug
    }
}

/// Serialize `ws` as pretty JSON to `path`, creating parent directories.
pub fn save_to_path(ws: &Workspace, path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string_pretty(ws)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(path, json)
}

/// Save `ws` into `workspaces_dir()` under a slug derived from its name,
/// avoiding clobbering an unrelated existing file. Returns the written path.
pub fn save(ws: &Workspace) -> std::io::Result<PathBuf> {
    let dir = workspaces_dir();
    let stem = slugify(&ws.name);
    let mut path = dir.join(format!("{stem}.json"));
    let mut n = 2;
    while path.exists() && !overwrites_same_name(&path, &ws.name) {
        path = dir.join(format!("{stem}-{n}.json"));
        n += 1;
    }
    save_to_path(ws, &path)?;
    Ok(path)
}

/// True if the file at `path` is a workspace with the same name (so re-saving
/// under the same name overwrites rather than spawning `-2` duplicates).
fn overwrites_same_name(path: &Path, name: &str) -> bool {
    load_from_path(path)
        .map(|w| w.name == name)
        .unwrap_or(false)
}

/// Load and validate a workspace from `path`.
pub fn load_from_path(path: &Path) -> std::io::Result<Workspace> {
    let text = std::fs::read_to_string(path)?;
    let ws: Workspace = serde_json::from_str(&text)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if ws.schema > WORKSPACE_SCHEMA_VERSION {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "workspace was written by a newer version (schema {}, this build supports {})",
                ws.schema, WORKSPACE_SCHEMA_VERSION
            ),
        ));
    }
    Ok(ws)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_is_filesystem_safe() {
        assert_eq!(slugify("My Study / RT plan!"), "my-study-rt-plan");
        assert_eq!(slugify("  ---  "), "workspace");
        assert_eq!(slugify(""), "workspace");
        assert_eq!(slugify("Keep_Under-scores"), "keep_under-scores");
    }

    #[test]
    fn workspace_json_roundtrips() {
        let mut ws = Workspace::new_header("Demo".to_owned(), Some("desc".to_owned()));
        ws.tabs.push(TabRecipe {
            connection_address: "dimse://AET@host:104".to_owned(),
            kind: TabKind::Rtstruct,
            study_uid: Some("1.2.3".to_owned()),
            series_uid: Some("1.2.3.4".to_owned()),
            sop_uid: Some("1.2.3.4.5".to_owned()),
            sop_class_uid: Some("1.2.840.10008.5.1.4.1.1.481.3".to_owned()),
            reg_sop_uid: None,
            label: "RTSTRUCT".to_owned(),
            mpr: Some(MprState {
                window_center: 40.0,
                window_width: 400.0,
                cursor: [10.0, 20.0, 30.0],
                zoom: 1.5,
                maximized_quadrant: Some("axial".to_owned()),
                reg_secondary_wc: Some(35.0),
                reg_secondary_ww: Some(350.0),
                reg_drag_secondary: Some(true),
                reg_edit_mode: Some(true),
                reg_adjustment: Some([
                    [1.0, 0.0, 0.0, 3.0],
                    [0.0, 1.0, 0.0, -2.0],
                    [0.0, 0.0, 1.0, 0.5],
                    [0.0, 0.0, 0.0, 1.0],
                ]),
                reg_show_original: Some(true),
                structures: vec![StructureSetting {
                    source_key: "1.2.3.4.5".to_owned(),
                    name: "PTV".to_owned(),
                    visible: true,
                    color: [255, 0, 0, 255],
                    dvh_selected: true,
                    visibility_touched: true,
                }],
                geometry: vec![GeometryDto::Distance {
                    p1: [0.0, 0.0, 0.0],
                    p2: [1.0, 1.0, 1.0],
                }],
                ..Default::default()
            }),
            diff: None,
            patient: Some(PatientRecipe {
                id: "PID-1".to_owned(),
                name: "DOE^JANE".to_owned(),
                birth_date: "19850312".to_owned(),
                sex: "F".to_owned(),
            }),
            pdf_preview: false,
            rt_images: None,
        });

        ws.tabs.push(TabRecipe {
            connection_address: "dimse://AET@host:104".to_owned(),
            kind: TabKind::Diff,
            study_uid: None,
            series_uid: None,
            sop_uid: None,
            sop_class_uid: None,
            reg_sop_uid: None,
            label: "DIFF".to_owned(),
            mpr: None,
            diff: Some(DiffRecipe {
                left: DiffSideRecipe::Remote {
                    connection_address: "dimse://AET@host:104".to_owned(),
                    study_uid: "1.2".to_owned(),
                    series_uid: "1.2.3".to_owned(),
                    sop_uid: "1.2.3.4".to_owned(),
                    sop_class_uid: "1.2.840.10008.5.1.4.1.1.2".to_owned(),
                    label: "CT #1".to_owned(),
                },
                right: DiffSideRecipe::Local {
                    path: "/data/other.dcm".to_owned(),
                    sop_uid: "9.9.9.9".to_owned(),
                    label: "other.dcm".to_owned(),
                },
            }),
            // A cross-patient diff belongs to no single patient.
            patient: None,
            pdf_preview: false,
            rt_images: None,
        });

        let json = serde_json::to_string_pretty(&ws).expect("serialize");
        let back: Workspace = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(back.name, "Demo");
        assert_eq!(back.description.as_deref(), Some("desc"));
        assert_eq!(back.tabs.len(), 2);
        let diff = back.tabs[1].diff.as_ref().expect("diff");
        assert!(matches!(
            &diff.left,
            DiffSideRecipe::Remote { sop_uid, .. } if sop_uid == "1.2.3.4"
        ));
        assert!(matches!(
            &diff.right,
            DiffSideRecipe::Local { path, .. } if path == "/data/other.dcm"
        ));
        let tab = &back.tabs[0];
        assert_eq!(tab.kind, TabKind::Rtstruct);
        assert_eq!(tab.series_uid.as_deref(), Some("1.2.3.4"));
        let mpr = tab.mpr.as_ref().expect("mpr");
        assert_eq!(mpr.window_width, 400.0);
        assert_eq!(mpr.reg_secondary_wc, Some(35.0));
        assert_eq!(mpr.reg_secondary_ww, Some(350.0));
        assert_eq!(mpr.reg_drag_secondary, Some(true));
        assert_eq!(mpr.reg_edit_mode, Some(true));
        assert_eq!(mpr.reg_show_original, Some(true));
        assert_eq!(mpr.reg_adjustment.expect("reg adjustment")[0][3], 3.0);
        assert_eq!(mpr.structures.len(), 1);
        assert_eq!(mpr.structures[0].name, "PTV");
        assert!(matches!(mpr.geometry[0], GeometryDto::Distance { .. }));
        let patient = tab.patient.as_ref().expect("patient");
        assert_eq!(patient.id, "PID-1");
        assert_eq!(patient.birth_date, "19850312");
        assert!(back.tabs[1].patient.is_none());
    }

    /// A workspace written before patient demographics were saved still loads;
    /// its tabs simply carry no patient (the Viewer resolves them as they load).
    #[test]
    fn tab_recipe_without_patient_loads() {
        let json = r#"{
            "connection_address": "dimse://AET@host:104",
            "kind": "series",
            "series_uid": "1.2.3",
            "label": "CT"
        }"#;
        let recipe: TabRecipe = serde_json::from_str(json).expect("deserialize");
        assert!(recipe.patient.is_none());
        assert_eq!(recipe.label, "CT");
        assert!(!recipe.pdf_preview);
    }

    /// A PDF preview tab is saved as an attribute tab plus a flag, so a build
    /// that predates the preview still loads the workspace (plan-63 §6); the
    /// flag is left out of every other tab.
    #[test]
    fn pdf_preview_is_an_attribute_tab_with_a_flag() {
        let json = r#"{
            "connection_address": "dimse://AET@host:104",
            "kind": "attribute",
            "sop_uid": "1.2.3",
            "pdf_preview": true
        }"#;
        let recipe: TabRecipe = serde_json::from_str(json).expect("deserialize");
        assert_eq!(recipe.kind, TabKind::Attribute);
        assert!(recipe.pdf_preview);
        assert!(
            serde_json::to_string(&recipe)
                .unwrap()
                .contains("pdf_preview")
        );

        let plain = TabRecipe {
            pdf_preview: false,
            ..recipe
        };
        assert!(
            !serde_json::to_string(&plain)
                .unwrap()
                .contains("pdf_preview")
        );
    }

    /// An RT Image set tab is a series recipe plus its viewer state (plan-87
    /// §6): an older build ignores the field and opens the series in the MPR.
    /// The field is left out of every other tab.
    #[test]
    fn rt_images_is_a_series_tab_with_its_viewer_state() {
        use crate::ui::rt_image_viewer::{RtImageSort, RtImagesState};
        let json = r#"{
            "connection_address": "dicomweb://localhost:5136/dicomweb",
            "kind": "series",
            "study_uid": "1.2",
            "series_uid": "1.2.3",
            "label": "Eclipse DRRs",
            "rt_images": { "selected_sop_uid": "1.2.3.4", "sort": "gantry" }
        }"#;
        let recipe: TabRecipe = serde_json::from_str(json).expect("deserialize");
        assert_eq!(recipe.kind, TabKind::Series);
        let state = recipe.rt_images.as_ref().expect("rt_images");
        assert_eq!(state.selected_sop_uid.as_deref(), Some("1.2.3.4"));
        assert_eq!(state.sort, RtImageSort::Gantry);
        assert!(state.show_field, "absent means on");

        let saved = TabRecipe {
            rt_images: Some(RtImagesState {
                selected_sop_uid: None,
                sort: RtImageSort::Series,
                show_field: false,
            }),
            ..recipe.clone()
        };
        let back: TabRecipe =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        let state = back.rt_images.expect("round trip");
        assert_eq!(state.sort, RtImageSort::Series);
        assert!(!state.show_field);

        let plain = TabRecipe {
            rt_images: None,
            ..recipe
        };
        assert!(!serde_json::to_string(&plain).unwrap().contains("rt_images"));
    }

    #[test]
    fn rejects_newer_schema() {
        let dir = std::env::temp_dir().join(format!("ws_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("future.json");
        let mut ws = Workspace::new_header("Future".to_owned(), None);
        ws.schema = WORKSPACE_SCHEMA_VERSION + 1;
        save_to_path(&ws, &path).unwrap();
        assert!(load_from_path(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
