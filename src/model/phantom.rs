//! Synthetic head phantoms (plan-58): the recipe that reproduces one, and the
//! conversion of the renderer's output into the viewer's types.
//!
//! The renderer itself lives in the `phantom` crate; nothing here samples
//! anatomy.

use ::phantom::glam::DVec3;
use ::phantom::{Aabb, CtParams, Grid, PhantomParams, RoiMask, StructureInfo, Volume};
use egui::Color32;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::image_volume::ImageVolume;
use super::structures::{SegMask, Structure3D, StructureGeometry, StructureSource};

/// ROIs shown when a phantom opens; the rest start hidden so the viewer does
/// not build every mesh at once (plan-58 §6.2).
const INITIALLY_VISIBLE: &[&str] = &["external", "brain", "eye_l", "eye_r", "spinal_cord"];

/// Where a phantom is sampled (plan-58 §5.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GridPreset {
    /// 1 mm isotropic: the reference preview.
    #[default]
    Preview,
    /// 2 mm isotropic: a quick look while trying parameters.
    Quick,
    /// 512 × 512 over 250 mm, 0.625 mm slices: a thin-slice head CT.
    HeadCt,
    /// 512 × 512 over 250 mm, 5 mm slices.
    Thick,
}

/// Field of view of the scanner-like presets, mm.
const CT_FOV_MM: f64 = 250.0;
const CT_MATRIX: u32 = 512;

impl GridPreset {
    pub const ALL: [GridPreset; 4] = [
        GridPreset::Preview,
        GridPreset::Quick,
        GridPreset::HeadCt,
        GridPreset::Thick,
    ];

    pub fn label(self) -> &'static str {
        match self {
            GridPreset::Preview => "Preview — 1 mm isotropic",
            GridPreset::Quick => "Quick — 2 mm isotropic",
            GridPreset::HeadCt => "Head CT — 512², 0.625 mm slices",
            GridPreset::Thick => "Thick — 512², 5 mm slices",
        }
    }

    /// The grid for a head whose extent is `bounds`.
    pub fn grid(self, bounds: &Aabb) -> Grid {
        match self {
            GridPreset::Preview => Grid::iso(bounds, 1.0),
            GridPreset::Quick => Grid::iso(bounds, 2.0),
            GridPreset::HeadCt => ct_grid(bounds, 0.625),
            GridPreset::Thick => ct_grid(bounds, 5.0),
        }
    }
}

/// An axial 512² stack over a 250 mm field of view, centred on the head
/// in-plane and covering it from the bottom of the field of view upwards.
fn ct_grid(bounds: &Aabb, slice_mm: f64) -> Grid {
    let pixel = CT_FOV_MM / CT_MATRIX as f64;
    let min = bounds.min.as_dvec3();
    let max = bounds.max.as_dvec3();
    let centre = (min + max) / 2.0;
    let half = pixel * (CT_MATRIX as f64 - 1.0) / 2.0;
    let slices = (((max.z - min.z) / slice_mm).ceil() as u32).max(1) + 1;
    Grid::axis_aligned(
        [CT_MATRIX, CT_MATRIX, slices],
        [pixel, pixel, slice_mm],
        DVec3::new(centre.x - half, centre.y - half, min.z),
    )
}

/// Longest phantom name: a DICOM LO value. The exports append a suffix to
/// it for the SEG and RTSTRUCT series, so the form keeps it shorter
/// ([`MAX_NAME_FORM_CHARS`]).
pub const MAX_NAME_CHARS: usize = 64;
/// Longest name the form accepts: room for " segments" / " structures".
pub const MAX_NAME_FORM_CHARS: usize = 48;

/// Everything that reproduces a phantom exactly: anatomy, grid and CT
/// settings. Saved and loaded as JSON.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhantomRecipe {
    /// What the user calls this phantom; empty: none. A label only: it is
    /// not part of the [`fingerprint`](Self::fingerprint).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub anatomy: PhantomParams,
    pub grid: GridPreset,
    pub ct: CtParams,
}

impl PhantomRecipe {
    pub fn from_seed(seed: u64) -> Self {
        Self {
            anatomy: PhantomParams::from_seed(seed),
            ..Self::default()
        }
    }

    pub fn seed(&self) -> u64 {
        self.anatomy.seed
    }

    /// A short stable fingerprint: the same recipe gives the same phantom.
    /// The name is left out, so renaming a phantom keeps its identity (its
    /// preview tab, its deterministic UIDs).
    pub fn fingerprint(&self) -> String {
        let json = if self.name.is_empty() {
            serde_json::to_vec(self)
        } else {
            serde_json::to_vec(&Self {
                name: String::new(),
                ..self.clone()
            })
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
    /// "Phantom seed N".
    pub fn title(&self) -> String {
        self.dicom_name()
            .unwrap_or_else(|| format!("Phantom seed {}", self.seed()))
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
            None => format!("phantom_seed_{}", self.seed()),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        let mut recipe: Self =
            serde_json::from_str(text).map_err(|e| format!("not a phantom recipe: {e}"))?;
        recipe.anatomy.metastases.clamp();
        Ok(recipe)
    }

    /// Mark a recipe from an older anatomy as rendered by this build's. The
    /// head it gives differs from the one it was saved with (fields added
    /// since take their defaults), so the old version is returned for the
    /// user to be told; `None` when it already matches.
    pub fn upgrade_anatomy(&mut self) -> Option<u32> {
        let old = self.anatomy.version;
        (old != phantom::anatomy::ANATOMY_VERSION).then(|| {
            self.anatomy.version = phantom::anatomy::ANATOMY_VERSION;
            old
        })
    }
}

/// What a DICOM export writes besides the image itself (plan-58 §7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhantomExportSettings {
    pub patient_name: String,
    pub patient_id: String,
    /// Signed pixels with intercept 0, instead of the more common unsigned
    /// pixels with intercept −1024.
    pub signed_pixels: bool,
    /// Derive every UID from the recipe alone, so the same recipe always
    /// exports the same UIDs (test fixtures). Otherwise each export gets fresh
    /// UIDs and two exports of one seed can share an archive.
    pub deterministic_uids: bool,
    /// Also write the ROIs as a Segmentation (one segment per ROI).
    pub include_seg: bool,
    /// Also write the ROIs as an RT Structure Set (contours per slice).
    pub include_rtstruct: bool,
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
    /// Clearly synthetic patient identity for a seed.
    pub fn for_seed(seed: u64) -> Self {
        Self {
            patient_name: default_patient_name(seed),
            patient_id: default_patient_id(seed),
            signed_pixels: false,
            deterministic_uids: false,
            include_seg: true,
            include_rtstruct: true,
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
    ImageVolume {
        data,
        spacing: (
            g.spacing[2] as f32,
            g.spacing[1] as f32,
            g.spacing[0] as f32,
        ),
        origin: g.origin.as_vec3().to_array(),
        iop: Some([
            d.x_axis.x as f32,
            d.x_axis.y as f32,
            d.x_axis.z as f32,
            d.y_axis.x as f32,
            d.y_axis.y as f32,
            d.y_axis.z as f32,
        ]),
        modality: Some("CT".to_owned()),
        slice_source: None,
        mr: None,
    }
}

/// RT ROI Interpreted Type of a phantom ROI: the body outline, a metastasis
/// (a target, plan 60) or an organ.
pub fn interpreted_type(info: &StructureInfo) -> &'static str {
    if info.key == "external" {
        "EXTERNAL"
    } else if info.target {
        "GTV"
    } else {
        "ORGAN"
    }
}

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
                visible: INITIALLY_VISIBLE.contains(&info.key.as_str()),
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
        assert_eq!(v.spacing, (4.0, 4.0, 4.0));
        assert_eq!(v.origin, grid.origin.as_vec3().to_array());
        assert_eq!(v.iop, Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
    }

    #[test]
    fn masks_land_in_mpr_local_mm() {
        let (out, grid) = small();
        let masks = roi_masks(&out.labels, &out.structures);
        let source = StructureSource::default();
        let structures = to_structures(masks, &out.structures, &grid, &source);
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

    #[test]
    fn ct_presets_cover_the_head() {
        let a = Anatomy::build(&PhantomParams::default());
        let b = a.bounds();
        for preset in GridPreset::ALL {
            let g = preset.grid(&b);
            let gb = g.bounds();
            assert!(gb.min.x <= b.min.x && gb.max.x >= b.max.x, "{preset:?}");
            assert!(gb.min.y <= b.min.y && gb.max.y >= b.max.y, "{preset:?}");
            assert!(
                gb.min.z <= b.min.z + 1e-3 && gb.max.z >= b.max.z,
                "{preset:?}"
            );
        }
    }

    #[test]
    fn recipe_round_trips_and_fingerprints() {
        let r = PhantomRecipe::from_seed(17);
        assert_eq!(PhantomRecipe::from_json(&r.to_json()).unwrap(), r);
        assert_eq!(r.fingerprint(), r.clone().fingerprint());
        assert_ne!(r.fingerprint(), PhantomRecipe::from_seed(18).fingerprint());
        assert!(PhantomRecipe::from_json("{ nope").is_err());
    }

    #[test]
    fn the_name_labels_but_does_not_identify() {
        let unnamed = PhantomRecipe::from_seed(17);
        // An unnamed recipe writes no name: its JSON and fingerprint are
        // what they were before names existed.
        assert!(!unnamed.to_json().contains("\"name\""));
        assert_eq!(unnamed.title(), "Phantom seed 17");
        assert_eq!(unnamed.file_stem(), "phantom_seed_17");
        assert_eq!(unnamed.dicom_name(), None);

        let named = PhantomRecipe {
            name: "  Brain mets \\ test/1 ".to_owned(),
            ..unnamed.clone()
        };
        assert_eq!(named.fingerprint(), unnamed.fingerprint());
        assert_eq!(PhantomRecipe::from_json(&named.to_json()).unwrap(), named);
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
        assert_eq!(r.upgrade_anatomy(), None);
        r.anatomy.version = 1;
        let mut loaded = PhantomRecipe::from_json(&r.to_json()).unwrap();
        assert_eq!(loaded.upgrade_anatomy(), Some(1));
        assert_eq!(loaded.anatomy.version, phantom::anatomy::ANATOMY_VERSION);
    }
}
