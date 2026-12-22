//! Synthetic head phantoms (plan-58): the recipe that reproduces one, and the
//! conversion of the renderer's output into the viewer's types.
//!
//! The renderer itself lives in the `phantom` crate; nothing here samples
//! anatomy.

use ::phantom::anatomy::MetastasisMode;
use ::phantom::geometric::GEOMETRY_VERSION;
use ::phantom::structures::STRUCTURES_VERSION;
use ::phantom::glam::{DMat3, DVec3};
use ::phantom::{
    Aabb, Anatomy, CtParams, GeometricPhantom, Grid, Kernel, Phantom, PhantomParams, RoiMask,
    StructureInfo, Supersample, Volume,
};
use egui::Color32;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::image_volume::ImageVolume;
use super::phantom_structures::StructurePhantom;
use super::structures::{SegMask, Structure3D, StructureGeometry, StructureSource};

/// ROIs shown when a phantom opens; the rest start hidden so the viewer does
/// not build every mesh at once (plan-58 §6.2).
const INITIALLY_VISIBLE: &[&str] = &["external", "brain", "eye_l", "eye_r", "spinal_cord"];

/// The *internal* grid of a phantom (plan-58 §7.4): where the preview
/// renders, and the reference that exports are compared against.
/// Axis-aligned; where it lies is the kind's [`GridLayout`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum GridPreset {
    /// 1 mm isotropic: the reference preview.
    #[default]
    Preview,
    /// 2 mm isotropic: a quick look while trying parameters.
    Quick,
    /// Any pixel and slice spacing: what a virtual-ct project brings
    /// (plan-61 §7.2).
    Custom { xy_mm: f64, z_mm: f64 },
}

/// Field of view of a head's scanner-like presets, mm.
const HEAD_FOV_MM: f64 = 250.0;
const CT_MATRIX: u32 = 512;

/// How a kind places its grids in patient space (plan-61 §7.2). Either way,
/// when an export's slice spacing is a whole multiple of the internal one,
/// every export slice centre is an internal plane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GridLayout {
    /// The anatomical kinds (plan-58 §7.4): the internal grid starts at the
    /// phantom's lowest point; an export stack starts on the internal grid's
    /// first plane and is centred in-plane on the phantom over a field of
    /// view of `fov_mm`.
    Anchored { fov_mm: f64 },
    /// The geometric kind, as virtual-ct: every grid is centred on the body
    /// centre, patient (0, 0, 0). The internal grid has an odd count on each
    /// axis, so a voxel centre lies there; an export stack gets the slice
    /// count parity that puts its slice centres on internal planes; a 512²
    /// preset spans 512 internal pixels.
    Centred,
}

impl GridLayout {
    /// What a grid is centred on, and what a tilted stack turns about.
    fn centre(self, bounds: &Aabb) -> DVec3 {
        match self {
            GridLayout::Anchored { .. } => (bounds.min.as_dvec3() + bounds.max.as_dvec3()) / 2.0,
            GridLayout::Centred => DVec3::ZERO,
        }
    }
}

/// Number of voxels, `mm` apart and centred on 0, that cover `-half..=half`:
/// always odd.
fn centred_count(half: f64, mm: f64) -> u32 {
    2 * ((half / mm - 1e-9).ceil().max(0.0) as u32) + 1
}

/// `n` slices of `slice_mm`, centred on 0, adjusted so that each slice centre
/// lies on a plane of a centred stack with spacing `internal_mm` and an odd
/// count: virtual-ct's `aligned_slice_count`, with the roles swapped so the
/// internal grid (the reference) never moves. An even count puts its
/// centres at odd multiples of `slice_mm / 2`, which miss the planes when
/// the ratio is odd; such a count goes up by one. Unaligned spacings keep `n`.
fn aligned_slice_count(n: u32, slice_mm: f64, internal_mm: f64) -> u32 {
    let ratio = slice_mm / internal_mm;
    let m = ratio.round();
    let aligned = m >= 1.0 && (ratio - m).abs() < 1e-6;
    if aligned && !(m as u64).is_multiple_of(2) && n.is_multiple_of(2) {
        n + 1
    } else {
        n
    }
}

/// Smallest custom spacing the form and a loaded recipe allow, mm.
pub const MIN_CUSTOM_SPACING_MM: f64 = 0.1;

impl GridPreset {
    /// The fixed presets (*Custom* comes with its own values).
    pub const ALL: [GridPreset; 2] = [GridPreset::Preview, GridPreset::Quick];

    pub fn label(self) -> String {
        match self {
            GridPreset::Preview => "Preview — 1 mm isotropic".to_owned(),
            GridPreset::Quick => "Quick — 2 mm isotropic".to_owned(),
            GridPreset::Custom { xy_mm, z_mm } => {
                format!("Custom — {xy_mm} × {xy_mm} × {z_mm} mm")
            }
        }
    }

    /// The pixel spacing, mm.
    pub fn pixel_mm(self) -> f64 {
        match self {
            GridPreset::Preview => 1.0,
            GridPreset::Quick => 2.0,
            GridPreset::Custom { xy_mm, .. } => xy_mm.max(MIN_CUSTOM_SPACING_MM),
        }
    }

    /// The slice spacing, mm: how far apart the internal planes are.
    pub fn slice_mm(self) -> f64 {
        match self {
            GridPreset::Preview => 1.0,
            GridPreset::Quick => 2.0,
            GridPreset::Custom { z_mm, .. } => z_mm.max(MIN_CUSTOM_SPACING_MM),
        }
    }

    /// The spacing as it names the grid: "1 mm isotropic", "0.5 × 0.5 ×
    /// 2 mm".
    pub fn spacing_label(self) -> String {
        let (xy, z) = (self.pixel_mm(), self.slice_mm());
        if xy == z {
            format!("{xy} mm isotropic")
        } else {
            format!("{xy} × {xy} × {z} mm")
        }
    }

    /// The grid for a phantom whose extent is `bounds`, placed by `layout`.
    pub fn grid(self, bounds: &Aabb, layout: GridLayout) -> Grid {
        let (xy, z) = (self.pixel_mm(), self.slice_mm());
        if layout == GridLayout::Centred {
            let (min, max) = (bounds.min.as_dvec3(), bounds.max.as_dvec3());
            let half = min.abs().max(max.abs());
            let spacing = [xy, xy, z];
            let dims = [0, 1, 2].map(|a| centred_count(half[a], spacing[a]));
            let origin =
                DVec3::from_array([0, 1, 2].map(|a| -spacing[a] * (dims[a] - 1) as f64 / 2.0));
            return Grid::axis_aligned(dims, spacing, origin);
        }
        if xy == z {
            return Grid::iso(bounds, xy);
        }
        let size = bounds.size().as_dvec3();
        let n = |s: f64, mm: f64| ((s / mm).ceil() as u32).max(1) + 1;
        Grid::axis_aligned(
            [n(size.x, xy), n(size.y, xy), n(size.z, z)],
            [xy, xy, z],
            bounds.min.as_dvec3(),
        )
    }
}

/// The grid an export's CT is rendered on (plan-58 §7.4): the internal
/// grid, or a scanner-like axial 512² stack. The export renders the anatomy
/// again on it, so its slices get partial volume over their own thickness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum ExportGrid {
    /// The internal grid itself.
    #[default]
    Internal,
    Ct0625,
    Ct1,
    Ct2,
    Ct3,
    Ct5,
    /// A 512² stack with any pixel spacing, slice spacing (= thickness) and
    /// length along z, as virtual-ct's *Export Resolution* (plan-61 §7.2).
    Custom {
        pixel_mm: f64,
        slice_mm: f64,
        length_mm: f64,
    },
}

/// Longest custom export stack, mm: a whole-body scan.
pub const MAX_CUSTOM_LENGTH_MM: f64 = 2000.0;

impl ExportGrid {
    /// The fixed presets (*Custom* comes with its own values).
    pub const ALL: [ExportGrid; 6] = [
        ExportGrid::Internal,
        ExportGrid::Ct0625,
        ExportGrid::Ct1,
        ExportGrid::Ct2,
        ExportGrid::Ct3,
        ExportGrid::Ct5,
    ];

    pub fn label(self) -> String {
        match self {
            ExportGrid::Internal => "Internal grid".to_owned(),
            ExportGrid::Ct0625 => "512² × 0.625 mm".to_owned(),
            ExportGrid::Ct1 => "512² × 1 mm".to_owned(),
            ExportGrid::Ct2 => "512² × 2 mm".to_owned(),
            ExportGrid::Ct3 => "512² × 3 mm".to_owned(),
            ExportGrid::Ct5 => "512² × 5 mm".to_owned(),
            ExportGrid::Custom {
                pixel_mm,
                slice_mm,
                length_mm,
            } => format!(
                "Custom — 512² × {pixel_mm} mm pixels, {slice_mm} mm slices over {length_mm} mm"
            ),
        }
    }

    /// Slice spacing (= thickness) of a 512² stack, mm; `None` for the
    /// internal grid.
    pub fn slice_mm(self) -> Option<f64> {
        match self {
            ExportGrid::Internal => None,
            ExportGrid::Ct0625 => Some(0.625),
            ExportGrid::Ct1 => Some(1.0),
            ExportGrid::Ct2 => Some(2.0),
            ExportGrid::Ct3 => Some(3.0),
            ExportGrid::Ct5 => Some(5.0),
            ExportGrid::Custom { slice_mm, .. } => Some(slice_mm.max(MIN_CUSTOM_SPACING_MM)),
        }
    }

    /// The export grid for a phantom whose extent is `bounds`, rendered
    /// internally on `internal` and placed by `layout`. With a `turn`
    /// (*Tilted*, *Sheared*), the stack is turned about the layout's centre
    /// and resized to cover the phantom along its own axes; a 512² stack
    /// keeps its matrix and field of view.
    pub fn grid(
        self,
        internal: &Grid,
        bounds: &Aabb,
        layout: GridLayout,
        turn: Option<&Turn>,
    ) -> Grid {
        let axial = match self.slice_mm() {
            None => internal.clone(),
            Some(slice_mm) => {
                let (pixel_mm, length_mm) = match self {
                    ExportGrid::Custom {
                        pixel_mm,
                        length_mm,
                        ..
                    } => (
                        pixel_mm.max(MIN_CUSTOM_SPACING_MM),
                        Some(length_mm.clamp(slice_mm, MAX_CUSTOM_LENGTH_MM)),
                    ),
                    _ => match layout {
                        GridLayout::Anchored { fov_mm } => (fov_mm / CT_MATRIX as f64, None),
                        GridLayout::Centred => (internal.spacing[0], None),
                    },
                };
                ct_grid(internal, bounds, layout, pixel_mm, slice_mm, length_mm)
            }
        };
        match turn {
            None => axial,
            Some(turn) => turned(
                &axial,
                bounds,
                layout.centre(bounds),
                turn,
                self != ExportGrid::Internal,
            ),
        }
    }

    /// Whether every slice centre is a plane of an internal grid with
    /// spacing `internal_mm`: the slice spacing is a whole multiple of it
    /// (the layout makes one slice centre a plane by construction). With
    /// HDSS each CT slice then has its own contour plane.
    pub fn slices_on_internal_planes(self, internal_mm: f64) -> bool {
        self.slice_mm().is_none_or(|mm| {
            let ratio = mm / internal_mm;
            ratio > 0.5 && (ratio - ratio.round()).abs() < 1e-6
        })
    }
}

/// How the export grid lies in patient space, relative to the internal grid
/// (plan-58 §7.4). Frame of reference and anatomy stay; only the images
/// move.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportGeometry {
    /// Axis-aligned.
    #[default]
    Axial,
    /// An orthogonal stack in a rotated orientation: oblique IOP, slices
    /// along their normal.
    Tilted,
    /// A gantry-tilted CT: the image planes tilted about L–R, the slices
    /// advancing along S–I (the table feed), so the stack is sheared.
    Sheared,
}

/// How an export grid is turned away from axial.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    /// Image axes: row, column, plane normal.
    pub rotation: DMat3,
    /// Unit direction the slices advance along, at the axial grid's slice
    /// spacing; `None`: along the plane normal (an orthogonal stack).
    pub feed: Option<DVec3>,
}

/// A rotation by `deg` about the patient L–R, A–P and S–I axes, applied in
/// that order. `None` when every angle is (nearly) zero.
pub fn tilt_rotation(deg: [f64; 3]) -> Option<DMat3> {
    if deg.iter().all(|d| d.abs() < 1e-6) {
        return None;
    }
    let [lr, ap, si] = deg.map(f64::to_radians);
    Some(DMat3::from_rotation_z(si) * DMat3::from_rotation_y(ap) * DMat3::from_rotation_x(lr))
}

/// `axial` turned about `c`: image axes from the turn, slices
/// `axial.spacing[2]` apart along the feed direction. Each point is placed
/// by `(u, v, t)`: it lies `t` along the feed from `c` in some slice's
/// plane, `(u, v)` from that slice's centre. The grid covers the corners of
/// `bounds` in those coordinates (an affine map, so it then covers the whole
/// box); with `fixed_matrix` the in-plane matrix stays as it is, centred on
/// the feed line through `c`. A feed off the normal shears the stack.
fn turned(axial: &Grid, bounds: &Aabb, c: DVec3, turn: &Turn, fixed_matrix: bool) -> Grid {
    let rot = turn.rotation;
    let (x, y, n) = (rot.x_axis, rot.y_axis, rot.z_axis);
    let feed = turn.feed.unwrap_or(n);
    // Plane distance per unit of feed (the gantry tilt's cosine).
    let along = feed.dot(n);
    let step = axial.spacing[2];
    let coords: Vec<[f64; 3]> = bounds
        .corners()
        .iter()
        .map(|p| {
            let d = p.as_dvec3() - c;
            let t = d.dot(n) / along;
            let q = d - feed * t;
            [q.dot(x), q.dot(y), t]
        })
        .collect();
    let mut dims = axial.dims;
    let mut start = [0.0; 3];
    for a in 0..3 {
        let s = if a < 2 { axial.spacing[a] } else { step };
        let (lo, hi) = coords
            .iter()
            .map(|p| p[a])
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), d| {
                (lo.min(d), hi.max(d))
            });
        let fixed = fixed_matrix && a < 2;
        if !fixed {
            dims[a] = ((hi - lo) / s - 1e-9).ceil().max(0.0) as u32 + 1;
        }
        let centre = if fixed { 0.0 } else { (lo + hi) / 2.0 };
        start[a] = centre - s * (dims[a] - 1) as f64 / 2.0;
    }
    // Exactly zero for an orthogonal stack, not rounding noise.
    let shear = match turn.feed {
        None => [0.0; 2],
        Some(f) => [step * f.dot(x), step * f.dot(y)],
    };
    Grid {
        dims,
        spacing: [axial.spacing[0], axial.spacing[1], step * along],
        origin: c + x * start[0] + y * start[1] + feed * start[2],
        direction: rot,
        slab_thickness_mm: axial.slab_thickness_mm,
        shear,
    }
}

/// Where an export's RT Structure Set puts its contours (plan-58 §7.4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StructureSetProfile {
    /// IHE-RO BRTO: contours on the CT slices, each referencing its image.
    #[default]
    Brto,
    /// IHE-RO HDSS: contours on the internal grid's planes, traced from the
    /// internal labels, with ROI-level Source Pixel Planes and no image
    /// references. A coarse CT then carries fine contours.
    Hdss,
}

impl StructureSetProfile {
    pub fn name(self) -> &'static str {
        match self {
            StructureSetProfile::Brto => "BRTO",
            StructureSetProfile::Hdss => "HDSS",
        }
    }
}

/// An axial 512² stack of `pixel_mm` pixels, centred in-plane on the
/// layout's centre, with `slice_mm` slices: `length_mm` long, or covering
/// the internal grid's slices.
///
/// - *Anchored*: the first slice lies on the internal grid's first plane;
///   the stack goes upwards from there.
/// - *Centred*: centred on 0 too, with the count parity that keeps the
///   slice centres on internal planes ([`aligned_slice_count`]).
fn ct_grid(
    internal: &Grid,
    bounds: &Aabb,
    layout: GridLayout,
    pixel_mm: f64,
    slice_mm: f64,
    length_mm: Option<f64>,
) -> Grid {
    let centre = layout.centre(bounds);
    let half = pixel_mm * (CT_MATRIX as f64 - 1.0) / 2.0;
    let fixed = length_mm.map(|l| ((l / slice_mm).round() as u32).max(1));
    let (slices, z0) = match layout {
        GridLayout::Anchored { .. } => {
            let height = internal.nz().saturating_sub(1) as f64 * internal.spacing[2];
            let cover = ((height / slice_mm - 1e-9).ceil().max(0.0) as u32) + 1;
            (fixed.unwrap_or(cover), internal.origin.z)
        }
        GridLayout::Centred => {
            let half_z = internal.nz().saturating_sub(1) as f64 * internal.spacing[2] / 2.0;
            let n = fixed.unwrap_or_else(|| centred_count(half_z, slice_mm));
            let n = aligned_slice_count(n, slice_mm, internal.spacing[2]);
            (n, centre.z - slice_mm * (n - 1) as f64 / 2.0)
        }
    };
    Grid::axis_aligned(
        [CT_MATRIX, CT_MATRIX, slices],
        [pixel_mm, pixel_mm, slice_mm],
        DVec3::new(centre.x - half, centre.y - half, z0),
    )
}

/// Longest phantom name: a DICOM LO value. The exports append a suffix to
/// it for each series (modality, profile, grid), so the form keeps it
/// shorter ([`MAX_NAME_FORM_CHARS`]).
pub const MAX_NAME_CHARS: usize = 64;
/// Longest name the form accepts: room for a suffix like
/// " RTSS BRTO 0.625 mm". A longer suffix cuts the name, never itself.
pub const MAX_NAME_FORM_CHARS: usize = 40;

/// What kind of phantom a recipe builds, with that kind's parameters
/// (plan-61 §4.2). Saved externally tagged: `"kind": {"Cranial": {…}}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PhantomKind {
    /// The procedural head and neck (plan 58–60).
    Cranial(PhantomParams),
    /// A box body with geometric inserts (plan-61 §5, after virtual-ct).
    Geometric(GeometricPhantom),
    /// The ROIs of an RT Structure Set: its External as the body, the rest
    /// as inserts (plan-90).
    Structures(StructurePhantom),
}

impl Default for PhantomKind {
    fn default() -> Self {
        PhantomKind::Cranial(PhantomParams::default())
    }
}

impl PhantomKind {
    pub fn tag(&self) -> KindTag {
        match self {
            PhantomKind::Cranial(_) => KindTag::Cranial,
            PhantomKind::Geometric(_) => KindTag::Geometric,
            PhantomKind::Structures(_) => KindTag::Structures,
        }
    }
}

/// The kinds of phantom, to choose one by (plan-61 §8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KindTag {
    Cranial,
    Abdominal,
    Geometric,
    Structures,
}

impl KindTag {
    pub const ALL: [KindTag; 4] = [
        KindTag::Cranial,
        KindTag::Abdominal,
        KindTag::Geometric,
        KindTag::Structures,
    ];

    pub fn label(self) -> &'static str {
        match self {
            KindTag::Cranial => "Cranial",
            KindTag::Abdominal => "Abdominal",
            KindTag::Geometric => "Geometric",
            KindTag::Structures => "Structure set",
        }
    }

    /// A new recipe of this kind with the kind's defaults; `None` for a
    /// kind this build cannot make yet, or one that needs a source (a
    /// structure set, plan-90 §2.1).
    pub fn new_recipe(self, seed: u64) -> Option<PhantomRecipe> {
        match self {
            KindTag::Cranial => Some(PhantomRecipe::from_seed(seed)),
            KindTag::Geometric => Some(PhantomRecipe::geometric(GeometricPhantom::default())),
            KindTag::Abdominal | KindTag::Structures => None,
        }
    }
}

/// Everything that reproduces a phantom exactly: kind and its parameters,
/// grid and CT settings. Saved as part of a [`PhantomDefinition`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PhantomRecipe {
    /// What the user calls this phantom; empty: none. A label only: it is
    /// not part of the [`fingerprint`](Self::fingerprint).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub kind: PhantomKind,
    pub grid: GridPreset,
    pub ct: CtParams,
}

/// A recipe file: the phantom and how it is exported, saved and loaded as
/// JSON. The export settings stay out of the recipe's fingerprints: they
/// change the files written, not the phantom.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PhantomDefinition {
    #[serde(flatten)]
    pub recipe: PhantomRecipe,
    pub export: PhantomExportSettings,
}

impl PhantomDefinition {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        let mut def: Self =
            serde_json::from_str(text).map_err(|e| format!("not a phantom recipe: {e}"))?;
        if let Some(p) = def.recipe.cranial_mut() {
            p.metastases.clamp();
        }
        Ok(def)
    }
}

/// The layout a cranial recipe had before phantom kinds, which its
/// fingerprint keeps hashing: the same head keeps its preview tab and its
/// deterministic UIDs.
#[derive(Serialize)]
struct LegacyCranial<'a> {
    anatomy: &'a PhantomParams,
    grid: GridPreset,
    ct: &'a CtParams,
}

impl PhantomRecipe {
    /// A cranial phantom drawn from `seed`.
    pub fn from_seed(seed: u64) -> Self {
        Self {
            kind: PhantomKind::Cranial(PhantomParams::from_seed(seed)),
            ..Self::default()
        }
    }

    /// A geometric phantom with the kind's CT defaults: no blur, no noise,
    /// partial volume on a regular 4³ lattice as virtual-ct samples
    /// (plan-61 §8).
    pub fn geometric(g: GeometricPhantom) -> Self {
        Self {
            kind: PhantomKind::Geometric(g),
            ct: CtParams {
                kernel: Kernel::None,
                noise_sigma_hu: 0.0,
                supersample: Supersample::Regular(4),
                ..CtParams::default()
            },
            ..Self::default()
        }
    }

    /// The head's parameters, for a cranial recipe.
    pub fn cranial(&self) -> Option<&PhantomParams> {
        match &self.kind {
            PhantomKind::Cranial(p) => Some(p),
            _ => None,
        }
    }

    pub fn cranial_mut(&mut self) -> Option<&mut PhantomParams> {
        match &mut self.kind {
            PhantomKind::Cranial(p) => Some(p),
            _ => None,
        }
    }

    /// The shapes, for a geometric recipe.
    pub fn geometric_part(&self) -> Option<&GeometricPhantom> {
        match &self.kind {
            PhantomKind::Geometric(g) => Some(g),
            _ => None,
        }
    }

    pub fn geometric_mut(&mut self) -> Option<&mut GeometricPhantom> {
        match &mut self.kind {
            PhantomKind::Geometric(g) => Some(g),
            _ => None,
        }
    }

    /// A phantom made from a structure set, with the anatomical kinds' CT
    /// defaults (texture, blur, noise).
    pub fn structures(s: StructurePhantom) -> Self {
        Self {
            kind: PhantomKind::Structures(s),
            ..Self::default()
        }
    }

    /// The structure-set part, for a structure-based recipe.
    pub fn structures_part(&self) -> Option<&StructurePhantom> {
        match &self.kind {
            PhantomKind::Structures(s) => Some(s),
            _ => None,
        }
    }

    pub fn structures_mut(&mut self) -> Option<&mut StructurePhantom> {
        match &mut self.kind {
            PhantomKind::Structures(s) => Some(s),
            _ => None,
        }
    }

    /// The window the preview opens with and the export writes first:
    /// brain for a head, the materials' range for a geometric phantom.
    pub fn window(&self) -> (f64, f64) {
        match &self.kind {
            PhantomKind::Cranial(_) => (40.0, 80.0),
            PhantomKind::Geometric(g) => g.window(),
            PhantomKind::Structures(_) => (40.0, 400.0),
        }
    }

    /// The windows an export writes, first the one viewers open with:
    /// (centre, width, explanation).
    pub fn window_presets(&self) -> Vec<(f64, f64, &'static str)> {
        match &self.kind {
            PhantomKind::Cranial(_) => vec![(40.0, 80.0, "BRAIN"), (400.0, 2000.0, "BONE")],
            PhantomKind::Geometric(g) => {
                let (c, w) = g.window();
                vec![(c, w, "PHANTOM")]
            }
            PhantomKind::Structures(_) => {
                vec![(40.0, 400.0, "SOFT TISSUE"), (400.0, 2000.0, "BONE")]
            }
        }
    }

    /// What the study is when the phantom has no name.
    pub fn study_kind(&self) -> &'static str {
        match &self.kind {
            PhantomKind::Cranial(_) => "Phantom head CT",
            PhantomKind::Geometric(_) => "Geometric phantom",
            PhantomKind::Structures(_) => "Phantom from a structure set",
        }
    }

    /// Body Part Examined of the CT; none for a geometric phantom (CID 4031
    /// has no term for one, and virtual-ct writes none).
    pub fn body_part(&self) -> Option<&'static str> {
        match &self.kind {
            PhantomKind::Cranial(_) => Some("HEAD"),
            PhantomKind::Geometric(_) | PhantomKind::Structures(_) => None,
        }
    }

    /// A QA phantom (plan-61 §7.7): marked `QualityControlSubject YES` and
    /// `ContentQualification RESEARCH` besides `SyntheticData YES`.
    pub fn is_qc_subject(&self) -> bool {
        matches!(self.kind, PhantomKind::Geometric(_))
    }

    /// Whether ROI `key` is shown when the preview opens: a few for the
    /// head (the rest would build every mesh at once), all for a geometric
    /// phantom.
    pub fn initially_visible(&self, key: &str) -> bool {
        match &self.kind {
            PhantomKind::Cranial(_) => INITIALLY_VISIBLE.contains(&key),
            PhantomKind::Geometric(_) | PhantomKind::Structures(_) => true,
        }
    }

    /// The preview tab's label and ROI source: the name, or what the
    /// phantom is ("Phantom 7", "Geometric").
    pub fn tab_label(&self) -> String {
        match (&self.kind, self.dicom_name()) {
            (PhantomKind::Cranial(_), Some(name)) => name,
            (PhantomKind::Cranial(p), None) => format!("Phantom {}", p.seed),
            (PhantomKind::Geometric(_) | PhantomKind::Structures(_), _) => self.title(),
        }
    }

    /// A patient name that says what this is: `PHANTOM^SEED_<n>` for a
    /// head (plan-61 §7.7).
    pub fn default_patient_name(&self) -> String {
        match &self.kind {
            PhantomKind::Cranial(p) => default_patient_name(p.seed),
            PhantomKind::Geometric(_) | PhantomKind::Structures(_) => {
                let fallback = match self.kind {
                    PhantomKind::Geometric(_) => "GEOMETRIC",
                    _ => "STRUCTURES",
                };
                let name: String = self
                    .dicom_name()
                    .unwrap_or_else(|| fallback.to_owned())
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
                    .map(|c| {
                        if c == ' ' {
                            '_'
                        } else {
                            c.to_ascii_uppercase()
                        }
                    })
                    .take(MAX_NAME_CHARS - "PHANTOM^".len())
                    .collect();
                format!("PHANTOM^{name}")
            }
        }
    }

    /// The patient ID that goes with [`default_patient_name`](Self::default_patient_name).
    pub fn default_patient_id(&self) -> String {
        match &self.kind {
            PhantomKind::Cranial(p) => default_patient_id(p.seed),
            PhantomKind::Geometric(_) | PhantomKind::Structures(_) => {
                format!("PH-{}", self.phantom_fingerprint())
            }
        }
    }

    /// The patient sex an export writes by default: none for a head (it
    /// moves nothing in the anatomy), `O` for a geometric phantom.
    pub fn default_patient_sex(&self) -> String {
        match &self.kind {
            PhantomKind::Cranial(_) | PhantomKind::Structures(_) => String::new(),
            PhantomKind::Geometric(_) => "O".to_owned(),
        }
    }

    /// Whether the phantom has a target to prescribe a dose to (plan-61
    /// §7.5), without building it: a geometric shape with a dose, or a
    /// head's metastases. A random placement that fits no lesion still
    /// counts; the export checks the built phantom.
    pub fn has_targets(&self) -> bool {
        match &self.kind {
            PhantomKind::Cranial(p) => {
                let m = &p.metastases;
                match m.mode {
                    MetastasisMode::None => false,
                    MetastasisMode::Random => m.random.count > 0,
                    MetastasisMode::Defined => !m.defined.is_empty(),
                }
            }
            PhantomKind::Geometric(g) => g
                .visible()
                .any(|(_, s)| s.kind.is_valid() && s.dose_gy > 0.0),
            PhantomKind::Structures(s) => s.has_targets(),
        }
    }

    /// The seed the phantom is drawn from; 0 for a kind with nothing random.
    pub fn seed(&self) -> u64 {
        match &self.kind {
            PhantomKind::Cranial(p) => p.seed,
            PhantomKind::Geometric(_) | PhantomKind::Structures(_) => 0,
        }
    }

    /// Build the phantom: its tree, extent and warnings; no render. Fails
    /// for a structure-based recipe whose source is not attached or has no
    /// External (plan-90 §2.2).
    pub fn try_build(&self) -> Result<Phantom, String> {
        self.try_build_reporting(&mut |_, _| {})
    }

    /// [`try_build`](Self::try_build), calling `progress(done, total)` as it
    /// goes where the kind reports it (the structure-based one, whose build
    /// takes a while).
    pub fn try_build_reporting(
        &self,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Result<Phantom, String> {
        match &self.kind {
            PhantomKind::Cranial(p) => Ok(Anatomy::build(p)),
            PhantomKind::Geometric(g) => Ok(g.build()),
            PhantomKind::Structures(s) => s.build_reporting(progress),
        }
    }

    /// [`try_build`](Self::try_build) for a recipe that cannot fail.
    #[cfg(test)]
    pub fn build(&self) -> Phantom {
        self.try_build().expect("the test recipe builds")
    }

    /// The phantom's extent: what [`try_build`](Self::try_build)'s
    /// `bounds()` gives, without building a structure-based one, which is
    /// costly (plan-90 §8).
    pub fn bounds(&self) -> Result<Aabb, String> {
        match &self.kind {
            PhantomKind::Structures(s) => s.bounds(),
            _ => self.try_build().map(|p| p.bounds()),
        }
    }

    /// How the kind places its grids (plan-61 §7.2): a head as plan 58, with
    /// a 250 mm field of view; a geometric phantom centred on its body.
    pub fn grid_layout(&self) -> GridLayout {
        match &self.kind {
            PhantomKind::Cranial(_) => GridLayout::Anchored {
                fov_mm: HEAD_FOV_MM,
            },
            PhantomKind::Geometric(_) => GridLayout::Centred,
            PhantomKind::Structures(s) => GridLayout::Anchored {
                fov_mm: s.fov_mm(),
            },
        }
    }

    /// The internal grid for a phantom of this recipe whose extent is
    /// `bounds`: where the preview renders and HDSS contours lie.
    pub fn internal_grid(&self, bounds: &Aabb) -> Grid {
        self.grid.grid(bounds, self.grid_layout())
    }

    /// The internal grid and the grid the export's CT is rendered on, for a
    /// phantom of this recipe whose extent is `bounds`.
    pub fn grids(&self, settings: &PhantomExportSettings, bounds: &Aabb) -> (Grid, Grid) {
        let internal = self.internal_grid(bounds);
        let export = settings.export_grid.grid(
            &internal,
            bounds,
            self.grid_layout(),
            settings.turn().as_ref(),
        );
        (internal, export)
    }

    /// The version of the kind's model this recipe was made for ("anatomy
    /// v6"), as it names the model in the form and the exports.
    pub fn model_version(&self) -> String {
        match &self.kind {
            PhantomKind::Cranial(p) => format!("anatomy v{}", p.version),
            PhantomKind::Geometric(g) => format!("geometry v{}", g.version),
            PhantomKind::Structures(s) => format!("structures v{}", s.version),
        }
    }

    /// A short stable fingerprint: the same recipe gives the same phantom.
    /// The name is left out, so renaming a phantom keeps its identity (its
    /// preview tab, its deterministic UIDs). A cranial recipe hashes the
    /// layout it had before phantom kinds existed, so it keeps its
    /// fingerprint.
    pub fn fingerprint(&self) -> String {
        let json = match &self.kind {
            PhantomKind::Cranial(anatomy) => serde_json::to_vec(&LegacyCranial {
                anatomy,
                grid: self.grid,
                ct: &self.ct,
            }),
            _ => serde_json::to_vec(&Self {
                name: String::new(),
                ..self.clone()
            }),
        }
        .unwrap_or_default();
        hex::encode(&Sha256::digest(&json)[..8])
    }

    /// A fingerprint of the phantom alone (the kind and its parameters): the
    /// same phantom, whatever grid and CT settings it is rendered with. It
    /// keys the UIDs that stay fixed per phantom (study, frame of reference;
    /// plan-58 §7.4). A cranial recipe hashes its head parameters, as before
    /// phantom kinds.
    pub fn phantom_fingerprint(&self) -> String {
        let json = match &self.kind {
            PhantomKind::Cranial(anatomy) => serde_json::to_vec(anatomy),
            // The window is a display setting, not part of the phantom.
            PhantomKind::Geometric(g) => serde_json::to_vec(&GeometricPhantom {
                window: None,
                ..g.clone()
            }),
            // The resolved source is not saved; its hash is.
            PhantomKind::Structures(s) => serde_json::to_vec(s),
        }
        .unwrap_or_default();
        hex::encode(&Sha256::digest(&json)[..8])
    }

    /// The name as it may go into a DICOM LO value (64 characters, no
    /// backslash or control characters), trimmed; `None` when there is none.
    pub fn dicom_name(&self) -> Option<String> {
        let clean: String = self
            .name
            .chars()
            .filter(|c| *c != '\\' && !c.is_control())
            .collect();
        let clean = clean.trim();
        (!clean.is_empty()).then(|| clean.chars().take(MAX_NAME_CHARS).collect())
    }

    /// What the phantom is called on screen and in exports: its name, or
    /// "Phantom seed N"; a geometric one "Geometric <name>" or "Geometric
    /// phantom" (plan-61 §7.7).
    pub fn title(&self) -> String {
        match (&self.kind, self.dicom_name()) {
            (PhantomKind::Geometric(_), Some(name)) => format!("Geometric {name}"),
            (_, Some(name)) => name,
            (PhantomKind::Cranial(p), None) => format!("Phantom seed {}", p.seed),
            (PhantomKind::Geometric(_), None) => "Geometric phantom".to_owned(),
            (PhantomKind::Structures(s), None) if !s.source.label.trim().is_empty() => {
                format!("Phantom from {}", s.source.label.trim())
            }
            (PhantomKind::Structures(_), None) => "Structure set phantom".to_owned(),
        }
    }

    /// A file name stem for the recipe: the name with anything a file system
    /// might object to replaced, or `phantom_seed_N`.
    pub fn file_stem(&self) -> String {
        match self.dicom_name() {
            Some(name) => name
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect(),
            None => match &self.kind {
                PhantomKind::Cranial(p) => format!("phantom_seed_{}", p.seed),
                PhantomKind::Geometric(_) => "phantom_geometric".to_owned(),
                PhantomKind::Structures(_) => "phantom_structures".to_owned(),
            },
        }
    }

    /// Mark a recipe from an older model of its kind as rendered by this
    /// build's. The phantom it gives differs from the one it was saved with
    /// (fields added since take their defaults), so the old version is
    /// returned for the user to be told; `None` when it already matches.
    pub fn upgrade_model(&mut self) -> Option<u32> {
        match &mut self.kind {
            PhantomKind::Cranial(p) => {
                let old = p.version;
                (old != phantom::anatomy::ANATOMY_VERSION).then(|| {
                    p.version = phantom::anatomy::ANATOMY_VERSION;
                    old
                })
            }
            PhantomKind::Geometric(g) => {
                let old = g.version;
                (old != GEOMETRY_VERSION).then(|| {
                    g.version = GEOMETRY_VERSION;
                    old
                })
            }
            PhantomKind::Structures(s) => {
                let old = s.version;
                (old != STRUCTURES_VERSION).then(|| {
                    s.version = STRUCTURES_VERSION;
                    old
                })
            }
        }
    }
}

/// What a DICOM export writes besides the image itself (plan-58 §7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhantomExportSettings {
    pub patient_name: String,
    pub patient_id: String,
    /// `M`, `F`, `O` or empty.
    pub patient_sex: String,
    /// Signed pixels with intercept 0, instead of the more common unsigned
    /// pixels with intercept −1024.
    pub signed_pixels: bool,
    /// The grid the CT is rendered on.
    pub export_grid: ExportGrid,
    /// How the export grid lies relative to the internal grid.
    pub geometry: ExportGeometry,
    /// *Tilted*: rotation about the patient L–R, A–P and S–I axes, degrees.
    /// Kept while another geometry is selected, so switching back restores
    /// it.
    pub tilt_deg: [f64; 3],
    /// *Sheared*: the gantry tilt, degrees about L–R. Kept like `tilt_deg`.
    pub gantry_tilt_deg: f64,
    /// Derive the series and instance UIDs from the recipe and these
    /// settings alone, so the same export always writes the same UIDs (test
    /// fixtures). Otherwise each export gets fresh ones. Study and frame of
    /// reference are fixed per phantom either way, so several exports of one
    /// phantom form one data set (plan-58 §7.4).
    pub deterministic_uids: bool,
    /// Also write the ROIs as a Segmentation (one segment per ROI). Off by
    /// default: tick it in the form when a SEG is wanted.
    pub include_seg: bool,
    /// Also write the ROIs as an RT Structure Set (contours per slice).
    pub include_rtstruct: bool,
    /// Also write an RT Plan that prescribes a dose to every target and an
    /// RT Dose that holds it (plan-61 §7.5). Needs the RT Structure Set,
    /// which the plan references.
    pub include_rt_dose: bool,
    /// Where the RT Structure Set's contours lie.
    pub rtstruct_profile: StructureSetProfile,
    /// Type the contours of an ROI with holes `CLOSEDPLANAR_XOR`. Off: every
    /// contour is `CLOSED_PLANAR` and holes are plain nested polygons, which
    /// consumers read as XOR anyway; the explicit type is a late addition to
    /// the standard that most consumers do not support yet.
    pub flag_xor_holes: bool,
}

impl Default for PhantomExportSettings {
    fn default() -> Self {
        Self::for_seed(0)
    }
}

impl PhantomExportSettings {
    /// How the export grid is turned; `None` when it is axial (including a
    /// tilt of zero degrees).
    pub fn turn(&self) -> Option<Turn> {
        match self.geometry {
            ExportGeometry::Axial => None,
            ExportGeometry::Tilted => tilt_rotation(self.tilt_deg).map(|rotation| Turn {
                rotation,
                feed: None,
            }),
            ExportGeometry::Sheared => {
                tilt_rotation([self.gantry_tilt_deg, 0.0, 0.0]).map(|rotation| Turn {
                    rotation,
                    feed: Some(DVec3::Z),
                })
            }
        }
    }

    /// `GantryDetectorTilt` of the export: the gantry tilt of a sheared
    /// stack, 0 for an orthogonal one (axial or tilted).
    pub fn gantry_tilt(&self) -> f64 {
        match (self.geometry, self.turn()) {
            (ExportGeometry::Sheared, Some(_)) => self.gantry_tilt_deg,
            _ => 0.0,
        }
    }

    /// The geometry as it names a series, e.g. " tilt 15°",
    /// " tilt 15°/5°/0°" (L–R/A–P/S–I) or " gantry tilt 15°"; empty when
    /// axial.
    pub fn geometry_label(&self) -> String {
        if self.turn().is_none() {
            return String::new();
        }
        let deg = |d: f64| format!("{}", (d * 100.0).round() / 100.0);
        match (self.geometry, self.tilt_deg) {
            (ExportGeometry::Sheared, _) => format!(" gantry tilt {}°", deg(self.gantry_tilt_deg)),
            (_, [lr, ap, si]) if ap.abs() < 1e-6 && si.abs() < 1e-6 => {
                format!(" tilt {}°", deg(lr))
            }
            (_, [lr, ap, si]) => format!(" tilt {}°/{}°/{}°", deg(lr), deg(ap), deg(si)),
        }
    }

    /// What of the geometry changes the output, for the series UID key:
    /// nothing when axial, the angles in use otherwise.
    pub fn geometry_key(&self) -> String {
        match (self.geometry, self.turn()) {
            (_, None) => String::new(),
            (ExportGeometry::Sheared, Some(_)) => format!("sheared:{}", self.gantry_tilt_deg),
            (_, Some(_)) => format!("tilted:{:?}", self.tilt_deg),
        }
    }

    /// Clearly synthetic patient identity for a cranial phantom's seed.
    pub fn for_seed(seed: u64) -> Self {
        Self::for_recipe(&PhantomRecipe::from_seed(seed))
    }

    /// The defaults for `recipe`, with its kind's synthetic patient.
    pub fn for_recipe(recipe: &PhantomRecipe) -> Self {
        Self {
            patient_name: recipe.default_patient_name(),
            patient_id: recipe.default_patient_id(),
            patient_sex: recipe.default_patient_sex(),
            signed_pixels: false,
            export_grid: ExportGrid::Internal,
            geometry: ExportGeometry::Axial,
            tilt_deg: [15.0, 0.0, 0.0],
            gantry_tilt_deg: 15.0,
            deterministic_uids: false,
            include_seg: false,
            include_rtstruct: true,
            include_rt_dose: false,
            rtstruct_profile: StructureSetProfile::Brto,
            flag_xor_holes: false,
        }
    }
}

pub fn default_patient_name(seed: u64) -> String {
    format!("PHANTOM^SEED_{seed}")
}

pub fn default_patient_id(seed: u64) -> String {
    format!("PH-{seed}")
}

/// The rendered HU volume as the viewer's [`ImageVolume`]. The layouts match
/// (`i` fastest = last index of `[nz, ny, nx]`), so this is one conversion
/// pass to `f32`.
pub fn to_image_volume(hu: &Volume<i16>) -> ImageVolume {
    let g = &hu.grid;
    let data = ndarray::Array3::from_shape_vec(
        (g.nz(), g.ny(), g.nx()),
        hu.data.iter().map(|v| *v as f32).collect(),
    )
    .expect("volume length matches its grid");
    let d = g.direction;
    ImageVolume::uniform(
        data,
        (
            g.spacing[2] as f32,
            g.spacing[1] as f32,
            g.spacing[0] as f32,
        ),
        g.origin.as_vec3().to_array(),
        Some([
            d.x_axis.x as f32,
            d.x_axis.y as f32,
            d.x_axis.z as f32,
            d.y_axis.x as f32,
            d.y_axis.y as f32,
            d.y_axis.z as f32,
        ]),
        Some("CT".to_owned()),
    )
}

/// RT ROI Interpreted Type of a phantom ROI: the one it carries (a
/// structure-based phantom's source type, plan-90 §4.3), else the body
/// outline, a metastasis (a target, plan 60), a structure with a dose
/// prescribed to it (plan-61 §7.5) or an organ.
pub fn interpreted_type(info: &StructureInfo) -> &str {
    if let Some(t) = &info.interpreted_type {
        t
    } else if info.key == "external" {
        "EXTERNAL"
    } else if info.target {
        "GTV"
    } else if info.dose_gy.is_some_and(|d| d > 0.0) {
        "PTV"
    } else {
        "ORGAN"
    }
}

/// The dose an RT Plan export prescribes to a structure, Gy (plan-61 §7.5):
/// its own, or 1 Gy for a metastasis (no per-lesion value yet); `None` for a
/// structure that is no target. At most [`MAX_DOSE_GY`], the RT Dose's range.
pub fn target_dose_gy(info: &StructureInfo) -> Option<f32> {
    if !info.roi || info.key == "external" {
        return None;
    }
    info.dose_gy
        .or(info.target.then_some(1.0))
        .filter(|d| *d > 0.0)
        .map(|d| d.min(MAX_DOSE_GY))
}

/// The largest dose an RT Dose export holds: 65 535 steps of 1 mGy.
pub const MAX_DOSE_GY: f32 = 65.0;

/// ROI masks as viewer structures, in MPR-local mm (patient mm minus the
/// volume origin, which is the grid's voxel 0). This is the one place the
/// phantom's structures change frame.
///
/// Voxel masks in the viewer are patient-axis aligned; masks on an oblique
/// grid are left out (none of the presets is oblique).
pub fn to_structures(
    masks: Vec<RoiMask>,
    structures: &[StructureInfo],
    grid: &Grid,
    source: &StructureSource,
    initially_visible: impl Fn(&str) -> bool,
) -> Vec<Structure3D> {
    if !grid.is_axis_aligned() {
        log::warn!("phantom: oblique grid, ROI masks not shown");
        return Vec::new();
    }
    let [dx, dy, dz] = grid.spacing.map(|s| s as f32);
    masks
        .into_iter()
        .filter_map(|m| {
            let info = structures.get((m.id as usize).checked_sub(1)?)?;
            let [r, g, b] = info.color;
            Some(Structure3D {
                name: info.name.clone(),
                interpreted_type: interpreted_type(info).to_owned(),
                roi_number: None,
                color: Color32::from_rgb(r, g, b),
                visible: initially_visible(&info.key),
                geometry: StructureGeometry::VoxelMask(SegMask {
                    origin_mm: [
                        m.min[0] as f32 * dx,
                        m.min[1] as f32 * dy,
                        m.min[2] as f32 * dz,
                    ],
                    spacing: (dz, dy, dx),
                    dims: (m.dims[2], m.dims[1], m.dims[0]),
                    occupancy: m.occupancy,
                }),
                source: source.clone(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::phantom::{Anatomy, CtRenderer, roi_masks};

    const HEAD: GridLayout = GridLayout::Anchored {
        fov_mm: HEAD_FOV_MM,
    };

    fn small() -> (::phantom::CtOutput, Grid) {
        let a = Anatomy::build(&PhantomParams::default());
        let grid = Grid::iso(&a.bounds(), 4.0);
        let out = CtRenderer::new(CtParams::default())
            .render(&a, &grid, None)
            .unwrap();
        (out, grid)
    }

    #[test]
    fn volume_keeps_values_and_geometry() {
        let (out, grid) = small();
        let v = to_image_volume(&out.hu);
        let (i, j, k) = (7, 11, 13);
        assert_eq!(v.data[[k, j, i]], out.hu.get(i, j, k) as f32);
        assert_eq!(v.geometry.uniform_spacing(), Some((4.0, 4.0, 4.0)));
        assert_eq!(v.origin, grid.origin.as_vec3().to_array());
        assert_eq!(v.iop, Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
    }

    #[test]
    fn masks_land_in_mpr_local_mm() {
        let (out, grid) = small();
        let masks = roi_masks(&out.labels, &out.structures);
        let source = StructureSource::default();
        let recipe = PhantomRecipe::default();
        let structures = to_structures(masks, &out.structures, &grid, &source, |k| {
            recipe.initially_visible(k)
        });
        let brain = structures.iter().find(|s| s.name == "Brain").unwrap();
        let StructureGeometry::VoxelMask(m) = &brain.geometry else {
            panic!("voxel mask expected")
        };
        // Every occupied mask voxel is a brain-subtree label at the same
        // patient position.
        let (nz, ny, nx) = m.dims;
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    if !m.at(z, y, x) {
                        continue;
                    }
                    let local = DVec3::new(
                        (m.origin_mm[0] + x as f32 * m.spacing.2) as f64,
                        (m.origin_mm[1] + y as f32 * m.spacing.1) as f64,
                        (m.origin_mm[2] + z as f32 * m.spacing.0) as f64,
                    );
                    let ijk = grid.world_to_voxel(local + grid.origin).round();
                    let l = out
                        .labels
                        .get(ijk.x as usize, ijk.y as usize, ijk.z as usize);
                    // Walk up to the root: the brain must be on the way.
                    let mut s = Some(&out.structures[l as usize - 1]);
                    let key = s.map(|s| s.key.clone()).unwrap_or_default();
                    while let Some(info) = s.filter(|i| i.key != "brain") {
                        s = info.parent.map(|p| &out.structures[p as usize - 1]);
                    }
                    assert!(s.is_some(), "{key} is not under the brain");
                }
            }
        }
        assert!(brain.visible);
        let skull = structures.iter().find(|s| s.name == "Skull").unwrap();
        assert!(!skull.visible);
    }

    /// A cranial and a geometric recipe: the P9 grid tests run for every
    /// kind (plan-61 X1).
    fn every_kind() -> Vec<PhantomRecipe> {
        vec![
            PhantomRecipe::default(),
            PhantomRecipe::geometric(::phantom::Template::Overlaps.phantom()),
        ]
    }

    /// Custom export grids whose slice counts come out even and odd, with
    /// spacings that are and are not multiples of 1 and 2 mm.
    fn custom_exports() -> Vec<ExportGrid> {
        [
            (1.0, 20.0),
            (2.0, 21.0),
            (2.0, 40.0),
            (3.0, 30.0),
            (1.5, 33.0),
        ]
        .map(|(slice_mm, length_mm)| ExportGrid::Custom {
            pixel_mm: 0.8,
            slice_mm,
            length_mm,
        })
        .to_vec()
    }

    #[test]
    fn grid_presets_cover_the_phantom() {
        for recipe in every_kind() {
            let b = recipe.build().bounds();
            let layout = recipe.grid_layout();
            let covers = |g: &Grid, what: String| {
                let gb = g.bounds();
                assert!(gb.min.x <= b.min.x && gb.max.x >= b.max.x, "{what}");
                assert!(gb.min.y <= b.min.y && gb.max.y >= b.max.y, "{what}");
                assert!(gb.min.z <= b.min.z + 1e-3 && gb.max.z >= b.max.z, "{what}");
            };
            for internal in GridPreset::ALL {
                let ig = internal.grid(&b, layout);
                covers(&ig, format!("{layout:?} {internal:?}"));
                for export in ExportGrid::ALL {
                    covers(
                        &export.grid(&ig, &b, layout, None),
                        format!("{layout:?} {internal:?} {export:?}"),
                    );
                }
            }
        }
    }

    /// Plan-61 §7.2: a custom internal grid has its own pixel and slice
    /// spacing and still covers the phantom; old presets keep their JSON.
    #[test]
    fn custom_internal_grids_cover_the_phantom() {
        let b = Anatomy::build(&PhantomParams::default()).bounds();
        let custom = GridPreset::Custom {
            xy_mm: 0.75,
            z_mm: 2.5,
        };
        let g = custom.grid(&b, HEAD);
        assert_eq!(g.spacing, [0.75, 0.75, 2.5]);
        let gb = g.bounds();
        assert!(gb.min.cmple(b.min).all() && gb.max.cmpge(b.max).all());
        assert_eq!(custom.spacing_label(), "0.75 × 0.75 × 2.5 mm");
        assert_eq!(GridPreset::Quick.spacing_label(), "2 mm isotropic");
        assert_eq!(
            serde_json::to_string(&GridPreset::Quick).unwrap(),
            "\"Quick\""
        );
        let json = serde_json::to_string(&custom).unwrap();
        assert_eq!(serde_json::from_str::<GridPreset>(&json).unwrap(), custom);
        assert!(ExportGrid::Ct5.slices_on_internal_planes(custom.slice_mm()));
    }

    /// Plan-58 P9 step 9.2: a 5 mm export of a 1 mm phantom has its slice
    /// centres on internal planes; 3 mm on a 2 mm grid does not.
    #[test]
    fn export_slices_lie_on_internal_planes_when_aligned() {
        for recipe in every_kind() {
            let b = recipe.build().bounds();
            let layout = recipe.grid_layout();
            let on_planes = |internal: GridPreset, export: ExportGrid| {
                let ig = internal.grid(&b, layout);
                let eg = export.grid(&ig, &b, layout, None);
                (0..eg.nz()).all(|k| {
                    let z = eg.voxel_to_world(DVec3::new(0.0, 0.0, k as f64)).z;
                    let plane = ig.world_to_voxel(DVec3::new(ig.origin.x, ig.origin.y, z)).z;
                    (plane - plane.round()).abs() < 1e-6
                })
            };
            let preview = GridPreset::Preview;
            let g = ExportGrid::Ct5.grid(&preview.grid(&b, layout), &b, layout, None);
            assert_eq!((g.nx(), g.ny()), (512, 512));
            assert_eq!(g.spacing[2], 5.0);
            assert_eq!(g.slab_thickness_mm, 5.0);
            for internal in GridPreset::ALL {
                for export in ExportGrid::ALL.into_iter().chain(custom_exports()) {
                    let aligned = export.slices_on_internal_planes(internal.slice_mm());
                    assert_eq!(
                        on_planes(internal, export),
                        aligned,
                        "{layout:?} {internal:?} {export:?}"
                    );
                }
            }
        }
        assert!(ExportGrid::Ct5.slices_on_internal_planes(1.0));
        assert!(ExportGrid::Internal.slices_on_internal_planes(2.0));
        assert!(!ExportGrid::Ct3.slices_on_internal_planes(2.0));
        assert!(!ExportGrid::Ct0625.slices_on_internal_planes(1.0));
        assert!(!ExportGrid::Ct1.slices_on_internal_planes(2.0));
    }

    /// Plan-61 §7.2: a geometric phantom's grids are centred on its body
    /// centre, patient (0, 0, 0), as virtual-ct's: the internal grid has a
    /// voxel there (odd counts), and every export stack is centred on it, for
    /// odd and even slice counts (virtual-ct's `test_geometry_alignment`).
    /// The slice count takes the parity that keeps the slice centres on
    /// internal planes (`test_grid_alignment`).
    #[test]
    fn geometric_grids_are_centred_on_the_body() {
        let recipe = every_kind().pop().unwrap();
        assert_eq!(recipe.grid_layout(), GridLayout::Centred);
        let b = recipe.build().bounds();
        let centre_of =
            |g: &Grid| g.voxel_to_world(DVec3::from_array(g.dims.map(|n| (n as f64 - 1.0) / 2.0)));
        for internal in [
            GridPreset::Preview,
            GridPreset::Quick,
            GridPreset::Custom {
                xy_mm: 0.7,
                z_mm: 2.5,
            },
        ] {
            let ig = internal.grid(&b, GridLayout::Centred);
            assert!(ig.dims.iter().all(|n| n % 2 == 1), "{:?}", ig.dims);
            assert!(centre_of(&ig).length() < 1e-9);
            let mut parities = std::collections::BTreeSet::new();
            for export in ExportGrid::ALL.into_iter().chain(custom_exports()) {
                let eg = export.grid(&ig, &b, GridLayout::Centred, None);
                assert!(centre_of(&eg).length() < 1e-9, "{internal:?} {export:?}");
                parities.insert(eg.nz() % 2);
            }
            assert_eq!(parities.len(), 2, "{internal:?}: odd and even counts");
        }

        // The parity rule on its own: a 3 mm stack on 1 mm planes needs an
        // odd count, a 2 mm one may be even, an unaligned one is left alone.
        assert_eq!(aligned_slice_count(10, 3.0, 1.0), 11);
        assert_eq!(aligned_slice_count(11, 3.0, 1.0), 11);
        assert_eq!(aligned_slice_count(10, 2.0, 1.0), 10);
        assert_eq!(aligned_slice_count(10, 1.5, 1.0), 10);
        assert_eq!(aligned_slice_count(10, 0.5, 1.0), 10);
        assert_eq!(centred_count(10.0, 2.0), 11);
        assert_eq!(centred_count(10.5, 2.0), 13);
    }

    /// Plan-61 §7.2: the field of view of the 512² presets is the kind's:
    /// 250 mm for a head, 512 internal pixels for a geometric phantom.
    #[test]
    fn the_field_of_view_is_the_kinds() {
        for (recipe, pixel) in every_kind().into_iter().zip([250.0 / 512.0, 1.0]) {
            for internal in [GridPreset::Preview, GridPreset::Quick] {
                let recipe = PhantomRecipe {
                    grid: internal,
                    ..recipe.clone()
                };
                let settings = PhantomExportSettings {
                    export_grid: ExportGrid::Ct3,
                    ..PhantomExportSettings::for_recipe(&recipe)
                };
                let (_, g) = recipe.grids(&settings, &recipe.build().bounds());
                let want = match recipe.grid_layout() {
                    GridLayout::Anchored { .. } => pixel,
                    GridLayout::Centred => internal.pixel_mm(),
                };
                assert_eq!(g.spacing, [want, want, 3.0], "{recipe:?}");
            }
        }
    }

    /// Plan-61 §7.2: a *Custom* export grid is 512² with its own pixel and
    /// slice spacing and a slice count from its length, placed by the kind's
    /// layout; it round-trips through JSON.
    #[test]
    fn custom_export_grids_have_their_values() {
        let custom = ExportGrid::Custom {
            pixel_mm: 0.75,
            slice_mm: 2.5,
            length_mm: 100.0,
        };
        let json = serde_json::to_string(&custom).unwrap();
        assert_eq!(serde_json::from_str::<ExportGrid>(&json).unwrap(), custom);
        assert_eq!(custom.slice_mm(), Some(2.5));
        for recipe in every_kind() {
            let settings = PhantomExportSettings {
                export_grid: custom,
                ..PhantomExportSettings::for_recipe(&recipe)
            };
            let b = recipe.build().bounds();
            let (internal, g) = recipe.grids(&settings, &b);
            assert_eq!(g.dims, [512, 512, 40], "{:?}", recipe.grid_layout());
            assert_eq!(g.spacing, [0.75, 0.75, 2.5]);
            assert_eq!(g.slab_thickness_mm, 2.5);
            let first_z = g.origin.z;
            match recipe.grid_layout() {
                // From the internal grid's first plane upwards.
                GridLayout::Anchored { .. } => assert_eq!(first_z, internal.origin.z),
                GridLayout::Centred => assert_eq!(first_z, -2.5 * 39.0 / 2.0),
            }
        }
        // The length rounds to whole slices, never fewer than one.
        let short = ExportGrid::Custom {
            pixel_mm: 1.0,
            slice_mm: 4.0,
            length_mm: 1.0,
        };
        let recipe = PhantomRecipe::default();
        let b = recipe.build().bounds();
        let ig = recipe.internal_grid(&b);
        assert_eq!(short.grid(&ig, &b, recipe.grid_layout(), None).nz(), 1);
    }

    /// Plan-58 P9 step 9.5: a tilted export grid is the rotation, turned
    /// about the head, and still covers it; a 512² preset keeps its matrix.
    #[test]
    fn tilted_grids_turn_and_cover_the_head() {
        let b = Anatomy::build(&PhantomParams::default()).bounds();
        let internal = Grid::iso(&b, 4.0);
        assert_eq!(tilt_rotation([0.0; 3]), None);
        for deg in [[15.0, 0.0, 0.0], [10.0, -20.0, 30.0]] {
            let rot = tilt_rotation(deg).unwrap();
            let turn = Turn {
                rotation: rot,
                feed: None,
            };
            let g = ExportGrid::Internal.grid(&internal, &b, HEAD, Some(&turn));
            assert!(!g.is_sheared());
            assert_eq!(g.direction, rot);
            assert_eq!(g.spacing, internal.spacing);
            assert!(!g.is_axis_aligned());
            for corner in b.corners() {
                let v = g.world_to_voxel(corner.as_dvec3());
                for (a, n) in [v.x, v.y, v.z].into_iter().zip(g.dims) {
                    assert!(
                        a > -1e-6 && a < (n - 1) as f64 + 1e-6,
                        "{deg:?}: corner at {v}"
                    );
                }
            }
            let ct =
                ExportGrid::Ct5.grid(&GridPreset::Preview.grid(&b, HEAD), &b, HEAD, Some(&turn));
            assert_eq!((ct.nx(), ct.ny(), ct.spacing[2]), (512, 512, 5.0));
            assert_eq!(ct.slab_thickness_mm, 5.0);
            // In-plane centred on the head, slices covering it along the normal.
            let centre = (b.min.as_dvec3() + b.max.as_dvec3()) / 2.0;
            let c = ct.world_to_voxel(centre);
            assert!(
                (c.x - 255.5).abs() < 1e-6 && (c.y - 255.5).abs() < 1e-6,
                "{c}"
            );
            for corner in b.corners() {
                let k = ct.world_to_voxel(corner.as_dvec3()).z;
                assert!(k > -1e-6 && k < (ct.nz() - 1) as f64 + 1e-6);
            }
        }
    }

    /// Plan-58 P9 step 9.6: a sheared export grid tilts its planes about
    /// L–R and steps along S–I by the preset's spacing (the table feed);
    /// the planes are `feed · cos(tilt)` apart and the head stays covered.
    #[test]
    fn sheared_grids_step_along_the_table() {
        let b = Anatomy::build(&PhantomParams::default()).bounds();
        let settings = PhantomExportSettings {
            geometry: ExportGeometry::Sheared,
            gantry_tilt_deg: 20.0,
            ..PhantomExportSettings::default()
        };
        let turn = settings.turn().unwrap();
        let tilt = 20f64.to_radians();
        let internal = Grid::iso(&b, 4.0);
        for (export, feed) in [(ExportGrid::Internal, 4.0), (ExportGrid::Ct5, 5.0)] {
            let base = if export == ExportGrid::Internal {
                internal.clone()
            } else {
                GridPreset::Preview.grid(&b, HEAD)
            };
            let g = export.grid(&base, &b, HEAD, Some(&turn));
            g.validate().unwrap();
            assert!(g.is_sheared(), "{export:?}");
            assert!(g.direction.abs_diff_eq(DMat3::from_rotation_x(tilt), 1e-12));
            assert!(g.slice_step().abs_diff_eq(DVec3::new(0.0, 0.0, feed), 1e-9));
            assert!((g.spacing[2] - feed * tilt.cos()).abs() < 1e-9);
            assert_eq!(g.slab_thickness_mm, feed);
            // The internal preset covers the head on every axis; a 512²
            // preset keeps its field of view and only covers it in slices.
            let axes: &[usize] = if export == ExportGrid::Internal {
                &[0, 1, 2]
            } else {
                &[2]
            };
            for corner in b.corners() {
                let v = g.world_to_voxel(corner.as_dvec3());
                for &a in axes {
                    let (x, d) = ([v.x, v.y, v.z][a], g.dims[a]);
                    assert!(x > -1e-6 && x < (d - 1) as f64 + 1e-6, "{export:?}: {v}");
                }
            }
        }
        assert_eq!(settings.gantry_tilt(), 20.0);
        assert_eq!(settings.geometry_label(), " gantry tilt 20°");
        let tilted = PhantomExportSettings {
            geometry: ExportGeometry::Tilted,
            ..settings.clone()
        };
        assert_eq!(tilted.gantry_tilt(), 0.0);
        assert_ne!(tilted.geometry_key(), settings.geometry_key());
        let flat = PhantomExportSettings {
            gantry_tilt_deg: 0.0,
            ..settings
        };
        assert_eq!(flat.turn(), None);
        assert_eq!(flat.gantry_tilt(), 0.0);
        assert_eq!(flat.geometry_label(), "");
    }

    #[test]
    fn the_geometry_names_the_series() {
        let mut s = PhantomExportSettings::default();
        assert_eq!(s.geometry_label(), "");
        s.geometry = ExportGeometry::Tilted;
        assert_eq!(s.geometry_label(), " tilt 15°");
        s.tilt_deg = [10.0, -5.5, 0.0];
        assert_eq!(s.geometry_label(), " tilt 10°/-5.5°/0°");
        s.tilt_deg = [0.0; 3];
        assert_eq!(s.turn(), None);
        assert_eq!(s.geometry_label(), "");
    }

    /// A definition with its export settings, saved and loaded.
    fn round_trip(def: &PhantomDefinition) -> PhantomDefinition {
        PhantomDefinition::from_json(&def.to_json()).unwrap()
    }

    /// `r` with its default export settings.
    fn with_export(r: &PhantomRecipe) -> PhantomDefinition {
        PhantomDefinition {
            recipe: r.clone(),
            export: PhantomExportSettings::for_recipe(r),
        }
    }

    /// `r` saved with its default export settings and loaded again.
    fn round_trip_recipe(r: &PhantomRecipe) -> PhantomRecipe {
        round_trip(&with_export(r)).recipe
    }

    #[test]
    fn definition_round_trips_with_its_export_settings() {
        let recipe = PhantomRecipe {
            grid: GridPreset::Custom {
                xy_mm: 0.5,
                z_mm: 1.5,
            },
            ..PhantomRecipe::from_seed(17)
        };
        let def = PhantomDefinition {
            export: PhantomExportSettings {
                patient_name: "TEST^PHANTOM".to_owned(),
                export_grid: ExportGrid::Custom {
                    pixel_mm: 0.7,
                    slice_mm: 3.0,
                    length_mm: 150.0,
                },
                geometry: ExportGeometry::Tilted,
                tilt_deg: [10.0, -5.0, 0.0],
                include_seg: true,
                include_rt_dose: true,
                rtstruct_profile: StructureSetProfile::Hdss,
                deterministic_uids: true,
                ..PhantomExportSettings::for_recipe(&recipe)
            },
            recipe,
        };
        assert_eq!(round_trip(&def), def);
        let geometric = PhantomRecipe::geometric(GeometricPhantom::default());
        let def = PhantomDefinition {
            export: PhantomExportSettings::for_recipe(&geometric),
            recipe: geometric,
        };
        assert_eq!(round_trip(&def), def);
        assert!(PhantomDefinition::from_json("{ nope").is_err());
    }

    #[test]
    fn export_settings_leave_the_fingerprints_alone() {
        let r = PhantomRecipe::from_seed(17);
        assert_eq!(r.fingerprint(), r.clone().fingerprint());
        assert_ne!(r.fingerprint(), PhantomRecipe::from_seed(18).fingerprint());
        let def = PhantomDefinition {
            export: PhantomExportSettings {
                include_seg: true,
                ..PhantomExportSettings::for_recipe(&r)
            },
            recipe: r.clone(),
        };
        let loaded = round_trip(&def).recipe;
        assert_eq!(loaded.fingerprint(), r.fingerprint());
        assert_eq!(loaded.phantom_fingerprint(), r.phantom_fingerprint());
    }

    #[test]
    fn the_name_labels_but_does_not_identify() {
        let unnamed = PhantomRecipe::from_seed(17);
        // An unnamed recipe writes no name: its JSON and fingerprint are
        // what they were before names existed.
        assert!(!with_export(&unnamed).to_json().contains("\"name\""));
        assert_eq!(unnamed.title(), "Phantom seed 17");
        assert_eq!(unnamed.file_stem(), "phantom_seed_17");
        assert_eq!(unnamed.dicom_name(), None);

        let named = PhantomRecipe {
            name: "  Brain mets \\ test/1 ".to_owned(),
            ..unnamed.clone()
        };
        assert_eq!(named.fingerprint(), unnamed.fingerprint());
        assert_eq!(round_trip_recipe(&named), named);
        assert_eq!(named.title(), "Brain mets  test/1");
        assert_eq!(named.file_stem(), "Brain_mets__test_1");
        let long = PhantomRecipe {
            name: "x".repeat(100),
            ..unnamed
        };
        assert_eq!(long.dicom_name().unwrap().len(), MAX_NAME_CHARS);
    }

    #[test]
    fn old_recipes_are_upgraded_and_reported() {
        let mut r = PhantomRecipe::from_seed(3);
        assert_eq!(r.upgrade_model(), None);
        r.cranial_mut().unwrap().version = 1;
        let mut loaded = round_trip_recipe(&r);
        assert_eq!(loaded.upgrade_model(), Some(1));
        assert_eq!(
            loaded.cranial().unwrap().version,
            phantom::anatomy::ANATOMY_VERSION
        );
    }

    /// Plan-61 G2: a geometric recipe round-trips, has its kind's CT
    /// defaults, names itself by its kind, and its patient defaults follow
    /// its name and contents.
    #[test]
    fn geometric_recipes_describe_themselves() {
        use ::phantom::Template;
        let r = KindTag::Geometric.new_recipe(0).unwrap();
        assert_eq!(r.kind.tag(), KindTag::Geometric);
        assert_eq!(r.ct.kernel, Kernel::None);
        assert_eq!(r.ct.noise_sigma_hu, 0.0);
        assert_eq!(r.ct.supersample, Supersample::Regular(4));
        assert_eq!(round_trip_recipe(&r), r);
        assert!(with_export(&r).to_json().contains("\"Geometric\""));
        assert_eq!(r.title(), "Geometric phantom");
        assert_eq!(r.tab_label(), "Geometric phantom");
        assert_eq!(r.window(), (50.0, 220.0));
        assert_eq!(r.default_patient_name(), "PHANTOM^GEOMETRIC");
        assert_eq!(
            r.default_patient_id(),
            format!("PH-{}", r.phantom_fingerprint())
        );
        assert_eq!(r.model_version(), "geometry v1");
        assert!(r.initially_visible("shape_3"));
        let named = PhantomRecipe {
            name: "Mixed inserts".into(),
            ..r.clone()
        };
        assert_eq!(named.title(), "Geometric Mixed inserts");
        assert_eq!(named.default_patient_name(), "PHANTOM^MIXED_INSERTS");
        assert_eq!(named.fingerprint(), r.fingerprint());
        let mut other = r.clone();
        *other.geometric_mut().unwrap() = Template::Overlaps.phantom();
        assert_ne!(other.fingerprint(), r.fingerprint());
        assert_ne!(other.default_patient_id(), r.default_patient_id());
        assert_eq!(other.build().structures().len(), 5);
    }

    /// Plan-61 G0: a cranial head keeps the fingerprints it had before
    /// phantom kinds, so its preview tab and deterministic UIDs stay.
    #[test]
    fn cranial_fingerprints_are_stable() {
        let r = PhantomRecipe::from_seed(17);
        // Recorded before the refactor.
        assert_eq!(r.fingerprint(), "35a782a5410104a1");
        assert_eq!(r.phantom_fingerprint(), "0bf758aae7e13264");
        assert_eq!(
            PhantomRecipe::from_seed(0).fingerprint(),
            "d7c7592330a788d1"
        );
        let json = with_export(&r).to_json();
        assert!(json.contains("\"kind\"") && json.contains("\"Cranial\""));
        assert!(json.contains("\"export\""));
        assert!(!json.contains("supersample"), "Auto is not written");
        assert_eq!(round_trip_recipe(&r), r);
    }
}
