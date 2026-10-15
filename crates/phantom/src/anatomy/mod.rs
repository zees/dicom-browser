//! The head model: parameters and the structure tree built from them.
//!
//! The anatomy is built region by region (plan-58 §10, P4–P7); each region
//! adds its fields to [`PhantomParams`]: the head envelope (P4, [`head`]),
//! the cerebrum (P5, [`brain`]), the skull base and posterior fossa (P6,
//! [`fossa`]) and the neck (P7, [`neck`]).
//!
//! Coordinates: patient LPS mm, `+x` = patient left, `+y` = posterior,
//! `+z` = superior; origin at the AC–PC midpoint.

mod brain;
mod fossa;
mod head;
pub mod metastases;
mod neck;

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::aabb::Aabb;
use crate::rng::SplitMix64;
use crate::tree::{StructureInfo, StructureTree};

pub use brain::CortexParams;
pub use head::tooth_bit;
pub use metastases::{Lesion, Metastases, Metastasis, MetastasisMode, RandomMetastases, Region};

/// Bumped whenever a change to the anatomy code changes the output for an
/// existing seed, so a saved recipe can say which anatomy made it.
///
/// 1: P0 placeholder head. 2: P4 head envelope (skull base, face, teeth,
/// sinuses, ears). 3: P5 cerebrum (sulci, grey/white matter, ventricles,
/// deep grey matter, hippocampi, falx). 4: P6 skull base and posterior
/// fossa (sella, chiasm, inner and middle ears, mastoid air cells,
/// tentorium, brainstem, cerebellum with folia, cisterns). 5: P7 neck
/// (cervical spine, canal and cord, airway, larynx, oesophagus, vessels,
/// glands, muscles and fat planes; open foramen magnum). 6: slimmer neck
/// (radius 48 mm by default, drawn 44–52 instead of 57 and 52–62), its soft
/// tissue and viscera scaled with it.
///
/// Brain metastases (plan 60) did not bump it: without lesions, nothing
/// renders differently.
pub const ANATOMY_VERSION: u32 = 6;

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
    /// Neck radius (half its depth front to back) at the hyoid and below,
    /// mm. The neck's soft tissue and viscera scale with it.
    pub neck_radius_mm: f32,
    /// Size of the thyroid gland.
    pub thyroid_scale: f32,
    /// Size of the parotid glands.
    pub parotid_scale: f32,
    /// Right internal jugular vein's radius over the left's.
    pub jugular_ratio: f32,
    /// Lowest patient z (mm) of the field of view: the neck is cut here.
    pub fov_inferior_mm: f32,
    /// Soft tissue over the jaw (cheeks, masseter, chin), mm.
    pub face_soft_tissue_mm: f32,
    /// Nasion to nose tip, mm.
    pub nose_length_mm: f32,
    /// How far the nose tip stands in front of the nasion, mm.
    pub nose_projection_mm: f32,
    /// Size of the frontal sinus; below 0.05 it is absent (aplasia).
    pub frontal_sinus_scale: f32,
    /// Size of the maxillary sinuses.
    pub maxillary_sinus_scale: f32,
    /// Half the distance between the mandibular angles, mm.
    pub mandible_width_mm: f32,
    /// Auricle height, mm.
    pub ear_length_mm: f32,
    /// How far the back of the auricle stands off the head, degrees.
    pub ear_protrusion_deg: f32,
    /// Missing teeth, one bit each (see [`tooth_bit`]).
    pub missing_teeth: u32,
    /// Sulci and gyri.
    pub cortex: CortexParams,
    /// Brain metastases; none by default. Not drawn from the seed: they
    /// have a seed of their own.
    pub metastases: Metastases,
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
            neck_radius_mm: 48.0,
            thyroid_scale: 1.0,
            parotid_scale: 1.0,
            jugular_ratio: 1.15,
            fov_inferior_mm: -190.0,
            face_soft_tissue_mm: 10.0,
            nose_length_mm: 50.0,
            nose_projection_mm: 22.0,
            frontal_sinus_scale: 1.0,
            maxillary_sinus_scale: 1.0,
            mandible_width_mm: 48.0,
            ear_length_mm: 62.0,
            ear_protrusion_deg: 22.0,
            missing_teeth: 0,
            cortex: CortexParams::default(),
            metastases: Metastases::default(),
        }
    }
}

impl PhantomParams {
    /// Draw every value from its plausible adult range.
    pub fn from_seed(seed: u64) -> Self {
        let mut r = SplitMix64::new(seed);
        let mut u = |lo: f32, hi: f32| r.range_f32(lo, hi);
        let mut p = Self {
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
            neck_radius_mm: u(44.0, 52.0),
            thyroid_scale: u(0.8, 1.3),
            parotid_scale: u(0.85, 1.15),
            // The right one is the larger in most people.
            jugular_ratio: u(0.85, 1.5),
            face_soft_tissue_mm: u(8.0, 13.0),
            nose_length_mm: u(44.0, 56.0),
            nose_projection_mm: u(18.0, 26.0),
            // About one adult in twenty has no frontal sinus.
            frontal_sinus_scale: if u(0.0, 1.0) < 0.05 { 0.0 } else { u(0.6, 1.3) },
            maxillary_sinus_scale: u(0.85, 1.15),
            mandible_width_mm: u(44.0, 52.0),
            ear_length_mm: u(55.0, 69.0),
            ear_protrusion_deg: u(14.0, 32.0),
            ..Self::default()
        };
        p.missing_teeth = draw_missing_teeth(&mut r);
        p.cortex = CortexParams::draw(&mut |lo, hi| r.range_f32(lo, hi));
        p
    }

    pub(crate) fn texture_seed(&self, salt: u32) -> u32 {
        crate::rng::mix32(self.seed as u32 ^ (self.seed >> 32) as u32 ^ salt)
    }
}

/// Each tooth goes missing on its own: third molars often, the rest rarely.
fn draw_missing_teeth(r: &mut SplitMix64) -> u32 {
    let mut missing = 0;
    for (upper, left) in [(true, false), (true, true), (false, true), (false, false)] {
        for k in 0..8 {
            let chance = match k {
                7 => 0.35,
                5 | 6 => 0.06,
                3 | 4 => 0.04,
                _ => 0.015,
            };
            if r.unit() < chance {
                missing |= tooth_bit(upper, left, k);
            }
        }
    }
    missing
}

/// The metastases [`Anatomy::build`] puts in, and the warnings about them,
/// without building the tree: for a form that shows them before a render.
/// The brain's shapes are built only when there are any lesions.
pub fn place_lesions(params: &PhantomParams) -> (Vec<Lesion>, Vec<String>) {
    if params.metastases.mode == MetastasisMode::None {
        return (Vec::new(), Vec::new());
    }
    metastases::place(&params.metastases, &metastases::Room::new(params))
}

/// Step of the coarse sampling that finds the head's extent, mm.
const BOUNDS_STEP_MM: f32 = 3.0;

/// A built head: the structure tree plus the field of view it fills.
pub struct Anatomy {
    params: PhantomParams,
    tree: StructureTree,
    bounds: Aabb,
    lesions: Vec<Lesion>,
    warnings: Vec<String>,
}

impl Anatomy {
    /// Build the SDF tree and find its extent. Cheap: a coarse sampling, no
    /// rendering.
    pub fn build(params: &PhantomParams) -> Self {
        let (lesions, warnings) = place_lesions(params);
        let tree = StructureTree::build(vec![head::head(params, &lesions)]);
        let bounds = sampled_bounds(&tree, params.fov_inferior_mm);
        Self {
            params: params.clone(),
            tree,
            bounds,
            lesions,
            warnings,
        }
    }

    /// The metastases as placed, in ROI order (`GTV1` first).
    pub fn lesions(&self) -> &[Lesion] {
        &self.lesions
    }

    /// What the user should know about how the anatomy came out ("Placed 8
    /// of 10 metastases").
    pub fn warnings(&self) -> &[String] {
        &self.warnings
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

    /// The culling's certificates hold where they are hardest: in the folded
    /// cortex, whose sulci use a measured Lipschitz bound, in the cerebellar
    /// folia, and round displaced metastases. A ball declared uniform has
    /// that label everywhere inside it.
    #[test]
    fn uniform_balls_in_the_cortex_are_uniform() {
        uniform_balls_are_uniform(PhantomParams::from_seed(5));
        uniform_balls_are_uniform(with_lesions(PhantomParams::from_seed(5)));
    }

    /// 20 random metastases, 3–40 mm.
    fn with_lesions(mut p: PhantomParams) -> PhantomParams {
        p.metastases = Metastases {
            mode: MetastasisMode::Random,
            random: RandomMetastases {
                count: 20,
                ..RandomMetastases::default()
            },
            ..Metastases::default()
        };
        p
    }

    fn uniform_balls_are_uniform(p: PhantomParams) {
        use crate::rng::SplitMix64;
        let a = Anatomy::build(&p);
        let t = a.tree();
        let mut rng = SplitMix64::new(77);
        let (mut uniform, mut mixed) = (0, 0);
        for _ in 0..20_000 {
            let c = Vec3::new(
                rng.range_f32(-65.0, 65.0),
                rng.range_f32(-60.0, 90.0),
                rng.range_f32(-60.0, 75.0),
            );
            let r = rng.range_f32(0.3, 3.0);
            match t.classify(c, r) {
                Ok(l) => {
                    uniform += 1;
                    for _ in 0..12 {
                        let d = Vec3::new(
                            rng.range_f32(-1.0, 1.0),
                            rng.range_f32(-1.0, 1.0),
                            rng.range_f32(-1.0, 1.0),
                        );
                        let p = c + d.normalize_or_zero() * r * rng.range_f32(0.0, 1.0);
                        assert_eq!(t.label_at(p), l, "ball at {c} r {r}: {p}");
                    }
                }
                Err(_) => mixed += 1,
            }
        }
        assert!(
            uniform > 2000 && mixed > 2000,
            "{uniform} uniform, {mixed} mixed"
        );
    }

    /// The bound grids only skip work: labels and culling decisions are the
    /// same as without them, everywhere.
    #[test]
    fn acceleration_changes_nothing() {
        acceleration_changes_nothing_for(PhantomParams::from_seed(3));
        acceleration_changes_nothing_for(with_lesions(PhantomParams::from_seed(3)));
    }

    fn acceleration_changes_nothing_for(p: PhantomParams) {
        use crate::rng::SplitMix64;
        let a = Anatomy::build(&p);
        assert!(p.metastases.mode == MetastasisMode::None || a.lesions().len() == 20);
        let fast = StructureTree::build(vec![head::head(&p, a.lesions())]);
        let plain = StructureTree::build_unaccelerated(vec![head::head(&p, a.lesions())]);
        let b = a.bounds();
        let mut rng = SplitMix64::new(11);
        for _ in 0..200_000 {
            let q = Vec3::new(
                rng.range_f32(b.min.x, b.max.x),
                rng.range_f32(b.min.y, b.max.y),
                rng.range_f32(b.min.z, b.max.z),
            );
            assert_eq!(fast.label_at(q), plain.label_at(q), "at {q}");
            let r = rng.range_f32(0.3, 8.0);
            match (fast.classify(q, r), plain.classify(q, r)) {
                (Ok(a), Ok(b)) => assert_eq!(a, b, "at {q} r {r}"),
                (Err(a), Err(b)) => {
                    let s = q + Vec3::splat(r * 0.4);
                    assert_eq!(fast.label_in(&a, s), plain.label_in(&b, s), "at {q} r {r}");
                }
                (a, b) => panic!("at {q} r {r}: {:?} vs {:?}", a.ok(), b.ok()),
            }
        }
    }

    #[test]
    fn missing_teeth_are_one_bit_each() {
        let mut all = 0u32;
        for upper in [true, false] {
            for left in [true, false] {
                for k in 0..8 {
                    let bit = tooth_bit(upper, left, k);
                    assert_eq!(bit.count_ones(), 1);
                    assert_eq!(all & bit, 0);
                    all |= bit;
                }
            }
        }
        assert_eq!(all, u32::MAX);
        // Third molars go missing most often.
        let wisdom: u32 = [(true, true), (true, false), (false, true), (false, false)]
            .iter()
            .map(|&(u, l)| tooth_bit(u, l, 7))
            .sum();
        let (mut third, mut others) = (0, 0);
        for s in 0..400 {
            let m = PhantomParams::from_seed(s).missing_teeth;
            third += (m & wisdom).count_ones();
            others += (m & !wisdom).count_ones();
        }
        assert!(third > others / 2, "{third} vs {others}");
    }

    /// Render at 2 mm and check that every structure is there and air and
    /// bone have the intensities they should.
    fn sanity_check(seed: u64) {
        use crate::{CtParams, CtRenderer, Grid};
        let a = Anatomy::build(&PhantomParams::from_seed(seed));
        let grid = Grid::iso(&a.bounds(), 2.0);
        let ct = CtRenderer::new(CtParams {
            noise_sigma_hu: 0.0,
            ..CtParams::default()
        })
        .render(&a, &grid, None)
        .unwrap();
        let mut sum = vec![(0.0f64, 0usize); a.structures().len() + 1];
        for (h, l) in ct.hu.data.iter().zip(&ct.labels.data) {
            sum[*l as usize].0 += *h as f64;
            sum[*l as usize].1 += 1;
        }
        for info in a.structures() {
            let (s, n) = sum[info.id as usize];
            assert!(n > 0, "seed {seed}: {} is empty", info.key);
            let mean = s / n as f64;
            match info.tissue {
                // Thin air (the oral air film is 3 mm) loses some to partial
                // volume at 2 mm; anything below −200 is still air.
                crate::Tissue::Air => {
                    assert!(mean < -200.0, "seed {seed}: {}: {mean}", info.key)
                }
                crate::Tissue::CorticalBone | crate::Tissue::Enamel => {
                    assert!(mean > 500.0, "seed {seed}: {}: {mean}", info.key)
                }
                _ => {}
            }
        }
        // The head ends within a plausible box (bounds include ~11 mm of
        // air on each side).
        let size = a.bounds().size();
        assert!((160.0..215.0).contains(&size.x), "width {size}");
        assert!((210.0..270.0).contains(&size.y), "depth {size}");
    }

    #[test]
    fn seeds_render_sane_heads() {
        for seed in [0, 1] {
            sanity_check(seed);
        }
    }

    #[test]
    #[ignore = "slow: 20 seeds at 2 mm"]
    fn many_seeds_render_sane_heads() {
        for seed in 2..22 {
            sanity_check(seed);
        }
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
        assert_eq!(key(Vec3::new(31.0, -60.0, -30.0)), "vitreous_l");
        assert_eq!(key(Vec3::new(-31.0, -60.0, -30.0)), "vitreous_r");
        assert_eq!(key(Vec3::new(31.0, -68.4, -30.0)), "lens_l");
        assert_eq!(key(Vec3::new(27.0, -45.0, -24.0)), "orbit_l");
        assert_eq!(key(Vec3::new(13.0, -27.0, -29.0)), "optic_nerve_l");
        // Air: nasal cavity beside the septum, nasopharynx, sinuses, ear
        // canal.
        assert_eq!(key(Vec3::new(4.0, -50.0, -50.0)), "nasal_cavity");
        assert_eq!(key(Vec3::new(0.0, -8.0, -70.0)), "nasal_cavity");
        assert_eq!(key(Vec3::new(25.0, -52.0, -60.0)), "sinuses");
        assert_eq!(key(Vec3::new(-25.0, -52.0, -60.0)), "sinuses");
        assert_eq!(key(Vec3::new(0.0, -12.0, -36.0)), "sinuses");
        assert_eq!(key(Vec3::new(0.0, -73.5, -2.0)), "sinuses");
        assert_eq!(key(Vec3::new(60.0, 20.5, -46.5)), "ear_canals");
        // Jaws, teeth, nose.
        assert_eq!(key(Vec3::new(0.0, -69.0, -120.0)), "mandible_core");
        assert_eq!(key(Vec3::new(4.2, -72.6, -86.0)), "enamel");
        assert_eq!(key(Vec3::new(0.0, -100.0, -55.5)), "cartilage");
        // Straight up through the vertex: brain or falx, then skull, scalp,
        // air.
        let mut seen = Vec::new();
        for z in (60..110).map(|z| z as f32 + 0.37) {
            let k = key(Vec3::new(0.0, 12.0, z));
            if seen.last() != Some(&k) {
                seen.push(k);
            }
        }
        assert!(
            seen.ends_with(&[
                "skull".to_owned(),
                "diploe".to_owned(),
                "skull".to_owned(),
                "soft_tissue".to_owned(),
                "subcutaneous".to_owned(),
                "external".to_owned(),
                "outside".to_owned(),
            ]),
            "{seen:?}"
        );
        // Across the meandering midline above the corpus callosum: sulcal
        // CSF, the falx, sulcal CSF.
        let mut across = Vec::new();
        for x in (-120..120).map(|x| x as f32 * 0.1 + 0.03) {
            let k = key(Vec3::new(x, 30.0, 50.0));
            if across.last() != Some(&k) {
                across.push(k);
            }
        }
        let falx = across.iter().position(|k| k == "falx").expect("no falx");
        assert_eq!(across[falx - 1], "sulci", "{across:?}");
        assert_eq!(across[falx + 1], "sulci", "{across:?}");
        // Skull base and posterior fossa.
        assert_eq!(key(Vec3::new(0.0, -9.0, -19.0)), "optic_chiasm");
        assert_eq!(key(Vec3::new(0.0, -6.0, -25.0)), "pituitary");
        assert_eq!(key(Vec3::new(33.0, 15.0, -40.0)), "cochlea_l");
        assert_eq!(key(Vec3::new(-33.0, 15.0, -40.0)), "cochlea_r");
        assert_eq!(key(Vec3::new(40.0, 20.0, -46.0)), "sinuses");
        assert_eq!(key(Vec3::new(0.0, 24.0, -28.0)), "brainstem");
        assert_eq!(key(Vec3::new(0.0, 39.0, -38.0)), "ventricle_4");
        assert_eq!(key(Vec3::new(20.0, 48.0, 0.94)), "tentorium");
        assert!(
            ["cerebellum", "folia", "cerebellar_wm"]
                .contains(&key(Vec3::new(30.0, 60.0, -30.0)).as_str())
        );
        assert_eq!(key(Vec3::new(10.0, -16.0, 18.0)), "ventricles_lat");
        assert_eq!(key(Vec3::new(-10.0, -16.0, 18.0)), "ventricles_lat");
        assert_eq!(key(Vec3::new(0.0, 6.0, 4.0)), "ventricle_3");
        assert_eq!(key(Vec3::new(11.0, 14.0, 4.0)), "thalamus");
        assert_eq!(key(Vec3::new(-27.0, -3.0, 1.0)), "lentiform");
        assert_eq!(key(Vec3::new(31.0, 4.0, -16.0)), "hippocampus_l");
        assert_eq!(key(Vec3::new(25.0, 0.0, 35.0)), "white_matter");
        // Neck.
        assert_eq!(key(Vec3::new(0.0, 29.2, -130.0)), "spinal_cord");
        assert_eq!(key(Vec3::new(10.0, 29.7, -130.0)), "spinal_canal");
        assert_eq!(key(Vec3::new(0.0, 12.5, -141.0)), "c4_core");
        assert_eq!(key(Vec3::new(0.0, 12.1, -150.3)), "discs");
        assert_eq!(key(Vec3::new(0.0, 18.5, -80.0)), "c2_core");
        assert!(key(Vec3::new(0.0, 9.0, -79.0)).starts_with("c1"));
        // Soft tissue and viscera scale with the neck's girth.
        let soft =
            |x: f32, y: f32, z: f32| key(neck::soft_tissue_point(a.params(), Vec3::new(x, y, z)));
        assert_eq!(soft(0.0, -4.5, -100.0), "pharynx");
        assert_eq!(soft(0.0, -20.0, -132.0), "larynx_air");
        assert_eq!(soft(0.0, -16.0, -185.0), "tracheal_air");
        assert_eq!(soft(0.0, 0.3, -185.0), "esophagus");
        assert_eq!(soft(0.0, -33.0, -126.0), "hyoid");
        assert_eq!(soft(17.0, -16.0, -180.0), "thyroid");
        assert_eq!(soft(27.0, -8.0, -180.0), "carotid_l");
        assert_eq!(soft(-27.0, -8.0, -180.0), "carotid_r");
        assert_eq!(soft(37.0, 0.0, -150.0), "jugular_l");
        assert_eq!(soft(-37.0, 0.0, -150.0), "jugular_r");
        assert_eq!(key(Vec3::new(25.0, 16.0, -160.0)), "vertebral_a_l");
        assert_eq!(key(Vec3::new(56.0, 14.0, -72.0)), "parotid_l");
        assert_eq!(key(Vec3::new(-56.0, 14.0, -72.0)), "parotid_r");
        assert_eq!(soft(30.0, -26.0, -125.0), "submandibular_l");
        assert_eq!(soft(-30.0, -26.0, -125.0), "submandibular_r");
    }

    /// The medulla runs into the cord through an open foramen magnum, and
    /// the airway is one passage from the nasopharynx to the trachea.
    #[test]
    fn the_neck_is_connected() {
        for seed in [0, 1] {
            let a = Anatomy::build(&PhantomParams::from_seed(seed));
            let t = a.tree();
            let s = Vec3::from(a.params().head_scale);
            let at = |p: Vec3| {
                t.info(t.label_at(p))
                    .map_or("outside".to_owned(), |i| i.key.clone())
            };
            let key = |p: Vec3| at(p * s);
            let mut down = Vec::new();
            for z in (40..120).map(|z| -(z as f32) - 0.25) {
                let k = key(Vec3::new(0.0, 35.0, z));
                if down.last() != Some(&k) {
                    down.push(k);
                }
            }
            assert_eq!(down, ["brainstem", "spinal_cord"], "seed {seed}");
            let air = ["nasal_cavity", "pharynx", "larynx_air", "tracheal_air"];
            for p in [
                Vec3::new(0.0, -10.0, -55.0),
                Vec3::new(0.0, -4.5, -90.0),
                Vec3::new(0.0, -5.0, -110.0),
                Vec3::new(0.0, -20.0, -125.0),
                Vec3::new(0.0, -20.0, -132.0),
                Vec3::new(0.0, -21.0, -145.0),
                Vec3::new(0.0, -18.0, -160.0),
                Vec3::new(0.0, -16.0, -185.0),
                Vec3::new(0.0, -12.0, -240.0),
            ] {
                let k = at(neck::soft_tissue_point(a.params(), p));
                assert!(air.contains(&k.as_str()), "seed {seed}: {p} is {k}");
            }
        }
    }

    /// Across the form's whole range of neck radii the neck keeps its
    /// layout: the viscera and vessels where they belong, the airway open,
    /// and the skin at the hyoid's level about the radius in front of and
    /// behind the spine axis.
    #[test]
    fn the_neck_keeps_its_layout_at_every_girth() {
        for r in [42.0, 48.0, 57.0, 66.0] {
            let p = PhantomParams {
                neck_radius_mm: r,
                ..PhantomParams::default()
            };
            let a = Anatomy::build(&p);
            let t = a.tree();
            let key = |q: Vec3| {
                t.info(t.label_at(q))
                    .map_or("outside".to_owned(), |i| i.key.clone())
            };
            let soft =
                |x: f32, y: f32, z: f32| key(neck::soft_tissue_point(&p, Vec3::new(x, y, z)));
            for (q, want) in [
                ((0.0, -33.0, -126.0), "hyoid"),
                ((0.0, -20.0, -132.0), "larynx_air"),
                ((0.0, -18.0, -160.0), "larynx_air"),
                ((0.0, -16.0, -185.0), "tracheal_air"),
                ((17.0, -16.0, -180.0), "thyroid"),
                ((27.0, -8.0, -180.0), "carotid_l"),
                ((37.0, 0.0, -150.0), "jugular_l"),
                ((30.0, -26.0, -125.0), "submandibular_l"),
            ] {
                assert_eq!(soft(q.0, q.1, q.2), want, "r {r}: {q:?}");
            }
            // Depth of the neck below the larynx, front to back along the
            // midline at C6: about twice the radius.
            let z = -170.0;
            let inside = |y: f32| key(Vec3::new(0.0, y, z)) != "outside";
            let front = (-120..0).map(|y| y as f32).find(|y| inside(*y)).unwrap();
            let back = (0..160)
                .rev()
                .map(|y| y as f32)
                .find(|y| inside(*y))
                .unwrap();
            let depth = back - front;
            assert!(
                (depth - 2.0 * r).abs() < 0.12 * 2.0 * r,
                "r {r}: depth {depth} ({front} … {back})"
            );
        }
    }

    /// Vertebrae below the field of view are left out: their ROIs would be
    /// empty.
    #[test]
    fn the_spine_follows_the_field_of_view() {
        let has = |fov: f32, key: &str| {
            let p = PhantomParams {
                fov_inferior_mm: fov,
                ..PhantomParams::default()
            };
            Anatomy::build(&p).structures().iter().any(|i| i.key == key)
        };
        assert!(has(-190.0, "c7") && !has(-190.0, "t1"));
        assert!(has(-250.0, "t2") && !has(-250.0, "t3"));
        assert!(has(-137.0, "c4") && !has(-137.0, "c5"));
    }
}
