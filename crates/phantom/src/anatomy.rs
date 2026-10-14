//! The head model: parameters and the structure tree built from them.
//!
//! P0 builds a placeholder head (skin, fat, soft tissue, a two-table skull
//! with diploë, CSF, brain with cortex and lateral ventricles, eyes with
//! lenses, a neck). The real anatomy replaces it region by region (plan-58
//! §10, P4–P7); each region adds its fields to [`PhantomParams`].
//!
//! Coordinates: patient LPS mm, `+x` = patient left, `+y` = posterior,
//! `+z` = superior; origin at the AC–PC midpoint.

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::aabb::Aabb;
use crate::noise::NoiseSpec;
use crate::rng::SplitMix64;
use crate::sdf::Sdf;
use crate::tissue::Tissue;
use crate::tree::{Node, StructureInfo, StructureTree};

/// Bumped whenever a change to the anatomy code changes the output for an
/// existing seed, so a saved recipe can say which anatomy made it.
pub const ANATOMY_VERSION: u32 = 1;

/// Everything that varies between phantoms. Drawn from a seed, every field
/// can be overridden, and the whole set round-trips through serde, so any
/// phantom can be reproduced exactly.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhantomParams {
    /// The anatomy code version this set was made for.
    pub version: u32,
    /// Seeds the parameter draw and every texture.
    pub seed: u64,
    /// Head size factors: left–right, anterior–posterior, superior–inferior.
    pub head_scale: [f32; 3],
    /// Total skull vault thickness, mm.
    pub skull_thickness_mm: f32,
    /// Fraction of the vault that is diploë (between the two tables).
    pub diploe_fraction: f32,
    /// Skin + subcutaneous fat + galea over the vault, mm.
    pub scalp_thickness_mm: f32,
    /// CSF layer between brain surface and inner table, mm.
    pub csf_gap_mm: f32,
    /// Cortical gray matter thickness, mm.
    pub cortex_thickness_mm: f32,
    /// Scales the lateral ventricles (bigger with age).
    pub ventricle_scale: f32,
    /// Eye globe diameter, mm.
    pub globe_diameter_mm: f32,
    /// Distance between the globe centres, mm.
    pub interocular_mm: f32,
    /// Neck radius, mm.
    pub neck_radius_mm: f32,
    /// Lowest patient z (mm) of the field of view: the neck is cut here.
    pub fov_inferior_mm: f32,
}

impl Default for PhantomParams {
    /// The average adult: the middle of every range.
    fn default() -> Self {
        Self {
            version: ANATOMY_VERSION,
            seed: 0,
            head_scale: [1.0; 3],
            skull_thickness_mm: 6.5,
            diploe_fraction: 0.45,
            scalp_thickness_mm: 5.5,
            csf_gap_mm: 2.5,
            cortex_thickness_mm: 2.8,
            ventricle_scale: 1.0,
            globe_diameter_mm: 24.0,
            interocular_mm: 62.0,
            neck_radius_mm: 56.0,
            fov_inferior_mm: -190.0,
        }
    }
}

impl PhantomParams {
    /// Draw every value from its plausible adult range.
    pub fn from_seed(seed: u64) -> Self {
        let mut r = SplitMix64::new(seed);
        let mut u = |lo: f32, hi: f32| r.range_f32(lo, hi);
        Self {
            version: ANATOMY_VERSION,
            seed,
            head_scale: [u(0.93, 1.07), u(0.93, 1.07), u(0.95, 1.05)],
            skull_thickness_mm: u(5.0, 8.0),
            diploe_fraction: u(0.35, 0.55),
            scalp_thickness_mm: u(4.0, 7.0),
            csf_gap_mm: u(1.8, 3.5),
            cortex_thickness_mm: u(2.5, 3.0),
            ventricle_scale: u(0.8, 1.4),
            globe_diameter_mm: u(23.0, 25.0),
            interocular_mm: u(58.0, 66.0),
            neck_radius_mm: u(50.0, 60.0),
            ..Self::default()
        }
    }

    fn texture_seed(&self, salt: u32) -> u32 {
        crate::rng::mix32(self.seed as u32 ^ (self.seed >> 32) as u32 ^ salt)
    }
}

/// Step of the coarse sampling that finds the head's extent, mm.
const BOUNDS_STEP_MM: f32 = 3.0;

/// A built head: the structure tree plus the field of view it fills.
pub struct Anatomy {
    params: PhantomParams,
    tree: StructureTree,
    bounds: Aabb,
}

impl Anatomy {
    /// Build the SDF tree and find its extent. Cheap: a coarse sampling, no
    /// rendering.
    pub fn build(params: &PhantomParams) -> Self {
        let tree = StructureTree::build(vec![placeholder_head(params)]);
        let bounds = sampled_bounds(&tree, params.fov_inferior_mm);
        Self {
            params: params.clone(),
            tree,
            bounds,
        }
    }

    pub fn params(&self) -> &PhantomParams {
        &self.params
    }

    pub fn tree(&self) -> &StructureTree {
        &self.tree
    }

    pub fn structures(&self) -> &[StructureInfo] {
        self.tree.structures()
    }

    /// The region worth rendering: the whole head down to the inferior edge
    /// of the field of view, with a few mm of air around it.
    pub fn bounds(&self) -> Aabb {
        self.bounds
    }
}

/// The body's extent from a coarse sampling of the label field.
///
/// Node boxes are loose (a smooth union grows its box by the whole blend
/// width), so the tree's own bounds would render a lot of air.
fn sampled_bounds(tree: &StructureTree, fov_inferior_mm: f32) -> Aabb {
    use rayon::prelude::*;

    let mut loose = tree.bounds();
    loose.min.z = loose.min.z.max(fov_inferior_mm);
    if loose.is_empty() {
        return loose;
    }
    let step = BOUNDS_STEP_MM;
    let n = (loose.size() / step).ceil().as_uvec3() + 1;
    let found = (0..n.z)
        .into_par_iter()
        .map(|k| {
            let mut b = Aabb::EMPTY;
            for j in 0..n.y {
                for i in 0..n.x {
                    let p = loose.min + Vec3::new(i as f32, j as f32, k as f32) * step;
                    if tree.label_at(p) != crate::tree::OUTSIDE {
                        b = b.union(&Aabb::new(p, p));
                    }
                }
            }
            b
        })
        .reduce(|| Aabb::EMPTY, |a, b| a.union(&b));
    if found.is_empty() {
        return found;
    }
    // One sampling step of uncertainty, plus some air around the head; none
    // below the field of view, where the neck is cut.
    let air = Vec3::new(8.0, 8.0, 5.0) + step;
    let mut b = Aabb::new(found.min - air, found.max + air);
    b.min.z = found.min.z.max(fov_inferior_mm);
    b
}

// ── Colours (sRGB) ──────────────────────────────────────────────────────────

const C_EXTERNAL: [u8; 3] = [0, 200, 0];
const C_BONE: [u8; 3] = [230, 220, 170];
const C_BRAIN: [u8; 3] = [255, 160, 200];
const C_VENTRICLES: [u8; 3] = [60, 140, 255];
const C_EYE: [u8; 3] = [255, 128, 0];
const C_LENS: [u8; 3] = [0, 220, 220];

/// The P0 head: right shapes, wrong detail.
fn placeholder_head(p: &PhantomParams) -> Node {
    let s = Vec3::from(p.head_scale);
    let sc = |x: f32, y: f32, z: f32| Vec3::new(x, y, z) * s;

    // Inner surface of the skull: an egg with a flat skull base, raised
    // in front where the orbits sit under the anterior cranial fossa.
    let cavity = Sdf::ellipsoid(sc(0.0, 12.0, 18.0), sc(70.0, 86.0, 60.0))
        .smooth_intersect(Sdf::half_space(Vec3::NEG_Z, 40.0 * s.z), 12.0)
        .smooth_subtract(
            Sdf::rounded_box(sc(0.0, -78.0, -48.0), sc(90.0, 40.0, 42.0), 4.0),
            10.0,
        );

    let t = p.skull_thickness_mm;
    let table = t * (1.0 - p.diploe_fraction) / 2.0;
    // Solid: the intracranial node is an earlier sibling and claims the
    // inside, so skull and cavity share one surface and leave no gap.
    let skull = cavity.clone().offset(t);
    let diploe = cavity
        .clone()
        .offset(t - table)
        .subtract(cavity.clone().offset(table));

    let intracranial = cavity.clone();
    let brain = cavity
        .clone()
        .offset(-p.csf_gap_mm)
        .displace(NoiseSpec::fbm(p.texture_seed(1), 0.03, 2), 1.0);
    let white = brain.clone().offset(-p.cortex_thickness_mm);
    let vs = p.ventricle_scale;
    let ventricles = Sdf::ellipsoid(
        sc(11.0, 0.0, 20.0),
        Vec3::new(5.5 * vs, 24.0 * vs.sqrt(), 8.0 * vs),
    )
    .mirror_x();

    // Body envelope: cranium, face and neck blended into one surface.
    let cranium = cavity.offset(t + p.scalp_thickness_mm);
    let face = Sdf::ellipsoid(sc(0.0, -34.0, -36.0), sc(60.0, 60.0, 62.0));
    let neck = Sdf::capsule(
        sc(0.0, 22.0, -55.0),
        Vec3::new(0.0, 28.0 * s.y, p.fov_inferior_mm - 120.0),
        p.neck_radius_mm,
    );
    let body = cranium.smooth_union(face, 20.0).smooth_union(neck, 25.0);

    let skin = 1.8;
    let fat = (p.scalp_thickness_mm - skin) * 0.55;

    // Eyes, built on the left (+x) and mirrored.
    let r = p.globe_diameter_mm / 2.0;
    let eye_c = Vec3::new(p.interocular_mm / 2.0, -66.0 * s.y, -26.0 * s.z);
    let eye = |side: &'static str| {
        let x = if side == "L" { 1.0 } else { -1.0 };
        let c = eye_c * Vec3::new(x, 1.0, 1.0);
        let lens_c = c + Vec3::new(0.0, -(r - 3.6), 0.0);
        let (orbit_key, eye_key, vitreous_key, lens_key, eye_name, lens_name) = if side == "L" {
            (
                "orbit_l",
                "eye_l",
                "vitreous_l",
                "lens_l",
                "Eye_L",
                "Lens_L",
            )
        } else {
            (
                "orbit_r",
                "eye_r",
                "vitreous_r",
                "lens_r",
                "Eye_R",
                "Lens_R",
            )
        };
        Node::new(
            orbit_key,
            "Orbital fat",
            Tissue::Fat,
            Sdf::ellipsoid(c + Vec3::new(0.0, 8.0, 0.0), Vec3::new(17.0, 25.0, 14.0)),
        )
        .child(
            Node::new(eye_key, eye_name, Tissue::Fibrous, Sdf::sphere(c, r))
                .tg263(C_EYE)
                .child(
                    Node::new(
                        vitreous_key,
                        "Vitreous",
                        Tissue::Vitreous,
                        Sdf::sphere(c, r - 1.0),
                    )
                    .child(
                        Node::new(
                            lens_key,
                            lens_name,
                            Tissue::Lens,
                            Sdf::ellipsoid(lens_c, Vec3::new(4.5, 2.0, 4.5)),
                        )
                        .tg263(C_LENS),
                    ),
                ),
        )
    };

    Node::new("external", "External", Tissue::Skin, body.clone())
        .tg263(C_EXTERNAL)
        .child(
            Node::new(
                "subcutaneous",
                "Subcutaneous fat",
                Tissue::Fat,
                body.clone().offset(-skin),
            )
            .child(
                Node::new(
                    "soft_tissue",
                    "Soft tissue",
                    Tissue::Muscle,
                    body.offset(-skin - fat),
                )
                .children([
                    eye("L"),
                    eye("R"),
                    Node::new(
                        "intracranial",
                        "Intracranial CSF",
                        Tissue::Csf,
                        intracranial,
                    )
                    .child(
                        Node::new("brain", "Brain", Tissue::GrayMatter, brain)
                            .tg263(C_BRAIN)
                            .child(
                                Node::new(
                                    "white_matter",
                                    "White matter",
                                    Tissue::WhiteMatter,
                                    white,
                                )
                                .child(
                                    Node::new(
                                        "ventricles_lat",
                                        "Ventricles_Lat",
                                        Tissue::Csf,
                                        ventricles,
                                    )
                                    .roi(C_VENTRICLES),
                                ),
                            ),
                    ),
                    Node::new("skull", "Skull", Tissue::CorticalBone, skull)
                        .roi(C_BONE)
                        .child(Node::new(
                            "diploe",
                            "Diploë",
                            Tissue::CancellousBone,
                            diploe,
                        )),
                ]),
            ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_round_trip_through_serde() {
        let p = PhantomParams::from_seed(42);
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<PhantomParams>(&json).unwrap(), p);
        // Missing fields take the default, so old recipes still load.
        let partial: PhantomParams = serde_json::from_str(r#"{"seed": 7}"#).unwrap();
        assert_eq!(partial.seed, 7);
        assert_eq!(
            partial.skull_thickness_mm,
            PhantomParams::default().skull_thickness_mm
        );
    }

    #[test]
    fn seeds_vary_within_ranges() {
        let a = PhantomParams::from_seed(1);
        let b = PhantomParams::from_seed(2);
        assert_ne!(a, b);
        assert_eq!(a, PhantomParams::from_seed(1));
        for s in 0..200 {
            let p = PhantomParams::from_seed(s);
            assert!((23.0..=25.0).contains(&p.globe_diameter_mm));
            assert!((5.0..=8.0).contains(&p.skull_thickness_mm));
        }
    }

    #[test]
    fn landmarks_land_in_the_right_structures() {
        let a = Anatomy::build(&PhantomParams::default());
        let t = a.tree();
        let key = |p: Vec3| {
            t.info(t.label_at(p))
                .map(|i| i.key.clone())
                .unwrap_or_else(|| "outside".to_owned())
        };
        assert_eq!(key(Vec3::new(0.0, 0.0, 150.0)), "outside");
        assert_eq!(key(Vec3::new(35.0, 10.0, 30.0)), "white_matter");
        assert_eq!(key(Vec3::new(11.0, 0.0, 20.0)), "ventricles_lat");
        assert_eq!(key(Vec3::new(-11.0, 0.0, 20.0)), "ventricles_lat");
        assert_eq!(key(Vec3::new(31.0, -66.0, -26.0)), "vitreous_l");
        assert_eq!(key(Vec3::new(-31.0, -66.0, -26.0)), "vitreous_r");
        assert_eq!(key(Vec3::new(31.0, -75.4, -26.0)), "lens_l");
        // Straight up through the vertex: brain, CSF, skull, scalp, air.
        let mut seen = Vec::new();
        for z in (60..110).map(|z| z as f32 + 0.37) {
            let k = key(Vec3::new(0.0, 12.0, z));
            if seen.last() != Some(&k) {
                seen.push(k);
            }
        }
        assert_eq!(
            seen,
            [
                "white_matter",
                "brain",
                "intracranial",
                "skull",
                "diploe",
                "skull",
                "soft_tissue",
                "subcutaneous",
                "external",
                "outside"
            ]
        );
    }
}
