//! Brain metastases (plan-60): placed at random or where the user says,
//! each its own ROI (`GTV1` …), with a necrotic core when large and
//! vasogenic oedema in the white matter around it.
//!
//! Placement (§4) is a pure function of the parameters and the brain's
//! shapes ([`Room`]); it runs before the tree is built, so the tree is never
//! evaluated twice.

use glam::Vec3;
use serde::{Deserialize, Serialize};

use super::PhantomParams;
use super::brain::{Deep, falx_shape, hull};
use super::fossa::{Fossa, brainstem};
use super::head::{Frame, posterior_fossa};
use crate::noise::NoiseSpec;
use crate::rng::{SplitMix64, mix32, mix64, unit_from_hash};
use crate::sdf::Sdf;
use crate::tissue::Tissue;
use crate::tree::Node;

pub(super) const C_EDEMA: [u8; 3] = [255, 220, 120];

/// Shades of red, one per lesion in turn.
const C_GTV: [[u8; 3]; 6] = [
    [255, 0, 0],
    [200, 0, 30],
    [255, 90, 90],
    [150, 0, 0],
    [255, 140, 130],
    [225, 45, 70],
];

/// How lesions are put into the phantom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetastasisMode {
    #[default]
    None,
    Random,
    Defined,
}

/// Brain metastases ([`PhantomParams::metastases`]). Both the random and
/// the defined settings are kept, so switching modes loses nothing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Metastases {
    pub mode: MetastasisMode,
    pub random: RandomMetastases,
    pub defined: Vec<Metastasis>,
    /// Scales every lesion's oedema margin; 0 switches oedema off.
    pub edema_scale: f32,
}

impl Default for Metastases {
    fn default() -> Self {
        Self {
            mode: MetastasisMode::None,
            random: RandomMetastases::default(),
            defined: Vec::new(),
            edema_scale: 1.0,
        }
    }
}

/// A number of lesions scattered over the brain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RandomMetastases {
    pub count: u32,
    pub min_diameter_mm: f32,
    pub max_diameter_mm: f32,
    /// The placement's own seed: rerolling keeps the anatomy.
    pub seed: u64,
}

impl Default for RandomMetastases {
    fn default() -> Self {
        Self {
            count: 5,
            min_diameter_mm: 3.0,
            max_diameter_mm: 40.0,
            seed: 0,
        }
    }
}

/// One lesion where the user put it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Metastasis {
    /// DICOM patient coordinates (LPS), mm: the exported CT's.
    pub center_mm: [f32; 3],
    pub diameter_mm: f32,
    pub hemorrhagic: bool,
    /// Oedema margin beyond the lesion, mm; `None` draws one as in random
    /// mode.
    pub edema_mm: Option<f32>,
}

impl Default for Metastasis {
    /// A 10 mm lesion in the left frontal white matter: always inside the
    /// brain.
    fn default() -> Self {
        Self {
            center_mm: [30.0, -30.0, 30.0],
            diameter_mm: 10.0,
            hemorrhagic: false,
            edema_mm: None,
        }
    }
}

/// Limits of the parameters (§3).
pub const MAX_COUNT: u32 = 100;
pub const RANDOM_DIAMETER_MM: (f32, f32) = (1.0, 60.0);
pub const DEFINED_DIAMETER_MM: (f32, f32) = (1.0, 80.0);
/// Largest drawn oedema margin, mm.
pub const MAX_EDEMA_MM: f32 = 30.0;

impl Metastases {
    /// Within the limits of §3: what the form enforces, applied to anything
    /// loaded.
    pub fn clamp(&mut self) {
        let finite = |v: f32, d: f32| if v.is_finite() { v } else { d };
        let r = &mut self.random;
        r.count = r.count.min(MAX_COUNT);
        let (lo, hi) = RANDOM_DIAMETER_MM;
        r.min_diameter_mm = finite(r.min_diameter_mm, 3.0).clamp(lo, hi);
        r.max_diameter_mm = finite(r.max_diameter_mm, 40.0).clamp(r.min_diameter_mm, hi);
        let (lo, hi) = DEFINED_DIAMETER_MM;
        for m in &mut self.defined {
            m.diameter_mm = finite(m.diameter_mm, 10.0).clamp(lo, hi);
            m.center_mm = m.center_mm.map(|v| finite(v, 0.0));
            m.edema_mm = m
                .edema_mm
                .map(|e| finite(e, 0.0).clamp(0.0, 2.0 * MAX_EDEMA_MM));
        }
        self.edema_scale = finite(self.edema_scale, 1.0).clamp(0.0, 5.0);
    }
}

/// Where in the brain a lesion lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Region {
    Cerebrum,
    Cerebellum,
    Brainstem,
}

/// A lesion as placed: what the tree is built from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lesion {
    pub center_mm: [f32; 3],
    pub diameter_mm: f32,
    pub hemorrhagic: bool,
    /// Oedema margin before [`Metastases::edema_scale`], mm.
    pub edema_mm: f32,
    pub region: Region,
}

impl Lesion {
    /// The same lesion as a defined one ("Convert to defined").
    pub fn to_defined(&self) -> Metastasis {
        Metastasis {
            center_mm: self.center_mm,
            diameter_mm: self.diameter_mm,
            hemorrhagic: self.hemorrhagic,
            edema_mm: Some(self.edema_mm),
        }
    }

    fn center(&self) -> Vec3 {
        Vec3::from(self.center_mm)
    }

    fn radius(&self) -> f32 {
        self.diameter_mm / 2.0
    }

    /// Seeds the shape's noise from the lesion's own numbers, so a lesion
    /// converted to a defined one keeps its exact shape.
    fn texture_seed(&self) -> u32 {
        let [x, y, z] = self.center_mm.map(f32::to_bits);
        mix32(mix32(mix32(x ^ 0x6D37) ^ y) ^ z) ^ mix32(self.diameter_mm.to_bits())
    }
}

/// The brain's shapes the placement tests against (§4).
pub(super) struct Room {
    /// The brain hull.
    hull: Sdf,
    /// Below the tentorium: cerebellum, brainstem and their CSF.
    fossa: Sdf,
    cerebellum: Sdf,
    brainstem: Sdf,
    /// Ventricles, deep grey nuclei, hippocampi, cisterns, falx, tentorium.
    avoid: Sdf,
}

impl Room {
    pub(super) fn new(p: &PhantomParams) -> Self {
        let f = Frame {
            s: Vec3::from(p.head_scale),
        };
        let fossa = Fossa::new(&f);
        let avoid = Sdf::union_all([
            Deep::new(&f, p).union(),
            fossa.ventricle_4,
            fossa.cisterns,
            fossa.magna,
            fossa.tentorium,
            falx_shape(&f, p),
        ]);
        Self {
            hull: hull(&f, p),
            fossa: posterior_fossa(&f),
            cerebellum: fossa.cerebellum,
            brainstem: brainstem(&f),
            avoid,
        }
    }

    fn region(&self, r: Region) -> &Sdf {
        match r {
            Region::Cerebrum => &self.hull,
            Region::Cerebellum => &self.cerebellum,
            Region::Brainstem => &self.brainstem,
        }
    }

    /// Which region a point lies in.
    fn region_at(&self, c: Vec3) -> Region {
        if self.brainstem.eval(c) < 0.0 {
            Region::Brainstem
        } else if self.fossa.eval(c) < 0.0 {
            Region::Cerebellum
        } else {
            Region::Cerebrum
        }
    }
}

/// Up to this much of the radius may reach out of the brain (§4.3).
const SURFACE_REACH: f32 = 0.2;
/// Clearance from the ventricles, deep nuclei, … and other lesions, mm.
const CLEARANCE_MM: f32 = 2.0;
/// Centres this close under the surface sit at the grey–white junction.
const JUNCTION_DEPTH_MM: f32 = 15.0;
/// Chance that a deeper centre is kept.
const DEEP_KEEP: f64 = 0.3;
/// Rejected candidates before a lesion is shrunk.
const ATTEMPTS: u32 = 2000;
/// Largest diameter per region, mm.
const BRAINSTEM_MAX_MM: f32 = 15.0;
const CEREBELLUM_MAX_MM: f32 = 30.0;
/// Clinical split (roughly by blood flow): cerebrum, cerebellum, the rest
/// brainstem.
const CEREBRUM_SHARE: f64 = 0.80;
const CEREBELLUM_SHARE: f64 = 0.15;
const HEMORRHAGIC_SHARE: f64 = 0.1;

/// Lesions and the warnings about them, numbered as their ROIs will be.
pub(super) fn place(m: &Metastases, room: &Room) -> (Vec<Lesion>, Vec<String>) {
    let mut m = m.clone();
    m.clamp();
    match m.mode {
        MetastasisMode::None => (Vec::new(), Vec::new()),
        MetastasisMode::Random => place_random(&m.random, room),
        MetastasisMode::Defined => place_defined(&m.defined, m.random.seed, room),
    }
}

/// Round to 0.1 mm: transcendental functions may differ in the last bit
/// between platforms, a rounded value practically never does.
fn tenth(v: f64) -> f32 {
    ((v * 10.0).round() / 10.0) as f32
}

/// The drawn oedema margin for a radius and a uniform draw.
fn edema_margin(r: f32, u: f64) -> f32 {
    tenth(u * (1.5 * r).min(MAX_EDEMA_MM) as f64)
}

fn place_random(rp: &RandomMetastases, room: &Room) -> (Vec<Lesion>, Vec<String>) {
    let (min, max) = (rp.min_diameter_mm, rp.max_diameter_mm);
    let mut placed: Vec<(usize, Lesion)> = Vec::new();
    // Per region, the smallest diameter that found no room at all: a later
    // lesion as large is skipped at once instead of searching again.
    let mut full = [f32::INFINITY; 3];
    for i in 0..rp.count as usize {
        // Its own stream: raising the count keeps the earlier lesions.
        let mut rng = SplitMix64::new(rp.seed ^ mix64(i as u64 + 0x6E7A_57A5));
        let u = rng.unit();
        let d = if max > min {
            tenth(min as f64 * (max as f64 / min as f64).powf(u)).clamp(min, max)
        } else {
            min
        };
        let v = rng.unit();
        let (region, cap) = if v < CEREBRUM_SHARE {
            (Region::Cerebrum, f32::INFINITY)
        } else if v < CEREBRUM_SHARE + CEREBELLUM_SHARE {
            (Region::Cerebellum, CEREBELLUM_MAX_MM)
        } else {
            (Region::Brainstem, BRAINSTEM_MAX_MM)
        };
        let mut d = d.min(cap.max(min));
        let hemorrhagic = rng.unit() < HEMORRHAGIC_SHARE;
        let edema_u = rng.unit();
        let slot = region as usize;
        let others: Vec<(Vec3, f32)> = placed
            .iter()
            .map(|(_, l)| (l.center(), l.radius()))
            .collect();
        let center = loop {
            if d >= full[slot] {
                break None;
            }
            if let Some(c) = find_spot(room, region, d / 2.0, &others, &mut rng) {
                break Some(c);
            }
            if d <= min {
                full[slot] = full[slot].min(d);
                break None;
            }
            d = tenth(d as f64 * 0.8).max(min);
        };
        if let Some(c) = center {
            placed.push((
                i,
                Lesion {
                    center_mm: c.to_array().map(|v| tenth(v as f64)),
                    diameter_mm: d,
                    hemorrhagic,
                    edema_mm: edema_margin(d / 2.0, edema_u),
                    region,
                },
            ));
        }
    }
    let mut warnings = Vec::new();
    if placed.len() < rp.count as usize {
        warnings.push(format!(
            "Placed {} of {} metastases: no room for the rest.",
            placed.len(),
            rp.count
        ));
    }
    // GTV1 is the largest; equal ones keep their drawing order.
    placed.sort_by(|(i, a), (j, b)| b.diameter_mm.total_cmp(&a.diameter_mm).then(i.cmp(j)));
    (placed.into_iter().map(|(_, l)| l).collect(), warnings)
}

/// A centre for a lesion of radius `r` in `region`, by rejection sampling
/// (§4.3); `None` after [`ATTEMPTS`] candidates.
fn find_spot(
    room: &Room,
    region: Region,
    r: f32,
    others: &[(Vec3, f32)],
    rng: &mut SplitMix64,
) -> Option<Vec3> {
    let shape = room.region(region);
    let b = shape.bbox().grow(-(1.0 - SURFACE_REACH) * r);
    if b.is_empty() {
        return None;
    }
    for _ in 0..ATTEMPTS {
        let c = Vec3::new(
            rng.range_f32(b.min.x, b.max.x),
            rng.range_f32(b.min.y, b.max.y),
            rng.range_f32(b.min.z, b.max.z),
        );
        // Cheapest first; the junction draw comes last so every candidate
        // uses the stream the same way up to it.
        let fits = others
            .iter()
            .all(|(o, ro)| c.distance(*o) >= r + ro + CLEARANCE_MM)
            && match region {
                Region::Cerebrum => room.fossa.eval(c) >= r + CLEARANCE_MM,
                Region::Cerebellum => room.brainstem.eval(c) >= 0.0,
                Region::Brainstem => true,
            }
            && shape.eval(c) <= -(1.0 - SURFACE_REACH) * r
            && (region == Region::Cerebrum || room.hull.eval(c) <= -(1.0 - SURFACE_REACH) * r)
            && room.avoid.eval(c) >= r + CLEARANCE_MM;
        if !fits {
            continue;
        }
        // Grey–white junction preference.
        let deep = region != Region::Brainstem && shape.eval(c) < -JUNCTION_DEPTH_MM;
        if deep && rng.unit() >= DEEP_KEEP {
            continue;
        }
        return Some(c);
    }
    None
}

fn place_defined(defined: &[Metastasis], seed: u64, room: &Room) -> (Vec<Lesion>, Vec<String>) {
    let mut warnings = Vec::new();
    let lesions: Vec<Lesion> = defined
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let c = Vec3::from(m.center_mm);
            let r = m.diameter_mm / 2.0;
            let edema_mm = m.edema_mm.unwrap_or_else(|| {
                let [x, y, z] = m.center_mm.map(f32::to_bits);
                let h = mix32(mix32(mix32(seed as u32 ^ x) ^ y) ^ z ^ m.diameter_mm.to_bits());
                edema_margin(r, unit_from_hash(h) as f64)
            });
            if room.hull.eval(c) > -r {
                warnings.push(format!("GTV{} reaches outside the brain.", i + 1));
            }
            Lesion {
                center_mm: m.center_mm,
                diameter_mm: m.diameter_mm,
                hemorrhagic: m.hemorrhagic,
                edema_mm,
                region: room.region_at(c),
            }
        })
        .collect();
    for (i, a) in lesions.iter().enumerate() {
        for (j, b) in lesions.iter().enumerate().skip(i + 1) {
            if a.center().distance(b.center()) < a.radius() + b.radius() {
                warnings.push(format!("GTV{} overlaps GTV{}.", i + 1, j + 1));
            }
        }
    }
    (lesions, warnings)
}

/// Relative noise displacement of a lesion's surface: round, not perfect.
const ROUGHNESS: f32 = 0.1;
/// Lesions at least this large have a necrotic core, mm.
const NECROSIS_FROM_MM: f32 = 20.0;

/// One node per lesion, `gtv1` …, and the oedema's shape (`None` when there
/// is none).
pub(super) fn nodes(lesions: &[Lesion], edema_scale: f32) -> (Vec<Node>, Option<Sdf>) {
    let gtvs = lesions
        .iter()
        .enumerate()
        .map(|(n, l)| {
            let (c, r) = (l.center(), l.radius());
            let seed = l.texture_seed();
            let bumpy = |r: f32, seed: u32| {
                Sdf::sphere(c, r).displace(
                    NoiseSpec::fbm(seed, 1.0 / (1.2 * r.max(1.5)), 2),
                    ROUGHNESS * r,
                )
            };
            let tissue = if l.hemorrhagic {
                Tissue::Hemorrhage
            } else {
                Tissue::Tumor
            };
            let k = n + 1;
            let node = Node::new(format!("gtv{k}"), format!("GTV{k}"), tissue, bumpy(r, seed))
                .target(C_GTV[n % C_GTV.len()]);
            if l.diameter_mm >= NECROSIS_FROM_MM {
                node.child(Node::new(
                    format!("gtv{k}_core"),
                    "Necrotic core",
                    Tissue::Necrosis,
                    bumpy(0.5 * r, seed ^ 0xC0AE),
                ))
            } else {
                node
            }
        })
        .collect();
    let spheres: Vec<Sdf> = lesions
        .iter()
        .filter(|l| l.edema_mm * edema_scale > 0.0)
        .map(|l| Sdf::sphere(l.center(), l.radius() + l.edema_mm * edema_scale))
        .collect();
    let edema = (!spheres.is_empty()).then(|| Sdf::union_all(spheres));
    (gtvs, edema)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aabb::Aabb;
    use crate::anatomy::Anatomy;
    use std::time::Instant;

    /// The box a lesion's oedema may reach.
    fn edema_box(l: &Lesion, scale: f32) -> Aabb {
        Aabb::around(l.center(), Vec3::splat(l.radius() + l.edema_mm * scale))
    }

    fn random(count: u32, min: f32, max: f32, seed: u64) -> Metastases {
        Metastases {
            mode: MetastasisMode::Random,
            random: RandomMetastases {
                count,
                min_diameter_mm: min,
                max_diameter_mm: max,
                seed,
            },
            ..Metastases::default()
        }
    }

    fn room() -> Room {
        Room::new(&PhantomParams::default())
    }

    #[test]
    fn placement_is_deterministic() {
        let room = room();
        let m = random(8, 3.0, 40.0, 5);
        assert_eq!(place(&m, &room), place(&m, &room));
        assert_ne!(place(&m, &room).0, place(&random(8, 3.0, 40.0, 6), &room).0);
    }

    #[test]
    fn lesions_fit_the_brain_and_keep_clear() {
        let room = room();
        for seed in 0..6 {
            let (lesions, _) = place(&random(12, 3.0, 40.0, seed), &room);
            assert!(!lesions.is_empty());
            for (i, l) in lesions.iter().enumerate() {
                let (c, r) = (l.center(), l.radius());
                assert!((3.0..=40.0).contains(&l.diameter_mm), "{l:?}");
                // Rounding the centre to 0.1 mm moves it by < 0.09 mm.
                let slack = 0.1;
                assert!(room.hull.eval(c) <= -0.8 * r + slack, "{l:?}");
                assert!(room.avoid.eval(c) >= r + CLEARANCE_MM - slack, "{l:?}");
                for o in &lesions[i + 1..] {
                    assert!(
                        c.distance(o.center()) >= r + o.radius() + CLEARANCE_MM - slack,
                        "{l:?} {o:?}"
                    );
                }
                assert!(l.edema_mm <= (1.5 * r).min(MAX_EDEMA_MM) + 0.05);
            }
            // Numbered largest first.
            assert!(
                lesions
                    .windows(2)
                    .all(|w| w[0].diameter_mm >= w[1].diameter_mm)
            );
        }
    }

    #[test]
    fn regions_follow_the_clinical_split() {
        let room = room();
        let mut n = [0usize; 3];
        let mut seed = 0;
        while n.iter().sum::<usize>() < 2000 {
            let (lesions, warnings) = place(&random(10, 3.0, 6.0, seed), &room);
            assert!(warnings.is_empty(), "seed {seed}: {warnings:?}");
            for l in lesions {
                n[l.region as usize] += 1;
                assert_eq!(room.region_at(l.center()), l.region, "{l:?}");
            }
            seed += 1;
        }
        let total = n.iter().sum::<usize>() as f64;
        let share = n.map(|k| k as f64 / total);
        assert!((share[0] - 0.80).abs() < 0.03, "{share:?}");
        assert!((share[1] - 0.15).abs() < 0.03, "{share:?}");
        assert!((share[2] - 0.05).abs() < 0.02, "{share:?}");
    }

    #[test]
    fn raising_the_count_keeps_the_earlier_lesions() {
        let room = room();
        let (five, _) = place(&random(5, 3.0, 40.0, 9), &room);
        let (six, _) = place(&random(6, 3.0, 40.0, 9), &room);
        assert_eq!(six.len(), 6);
        for l in &five {
            assert!(six.contains(l), "{l:?} moved");
        }
    }

    #[test]
    fn crowding_reports_and_finishes() {
        let room = room();
        let t = Instant::now();
        let (lesions, warnings) = place(&random(100, 40.0, 40.0, 1), &room);
        let took = t.elapsed();
        assert!(lesions.len() < 100);
        assert!(!lesions.is_empty());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains(&format!("{} of 100", lesions.len())));
        assert!(took.as_secs_f64() < 1.0, "took {took:?}");
    }

    #[test]
    fn defined_lesions_are_taken_as_given() {
        let room = room();
        let m = Metastases {
            mode: MetastasisMode::Defined,
            defined: vec![
                Metastasis::default(),
                Metastasis {
                    center_mm: [0.0, 0.0, 150.0],
                    diameter_mm: 12.0,
                    hemorrhagic: true,
                    edema_mm: Some(4.0),
                },
                Metastasis {
                    center_mm: [33.0, -30.0, 30.0],
                    ..Metastasis::default()
                },
            ],
            ..Metastases::default()
        };
        let (lesions, warnings) = place(&m, &room);
        assert_eq!(lesions.len(), 3);
        assert_eq!(lesions[1].center_mm, [0.0, 0.0, 150.0]);
        assert_eq!(lesions[1].edema_mm, 4.0);
        assert!(lesions[1].hemorrhagic);
        assert_eq!(
            warnings,
            [
                "GTV2 reaches outside the brain.".to_owned(),
                "GTV1 overlaps GTV3.".to_owned()
            ]
        );
        // The drawn oedema is the same each time.
        assert_eq!(place(&m, &room).0, lesions);
    }

    #[test]
    fn limits_are_clamped() {
        let mut m = random(1000, 0.0, 500.0, 0);
        m.defined.push(Metastasis {
            diameter_mm: f32::NAN,
            ..Metastasis::default()
        });
        m.clamp();
        assert_eq!(m.random.count, MAX_COUNT);
        assert_eq!(m.random.min_diameter_mm, 1.0);
        assert_eq!(m.random.max_diameter_mm, 60.0);
        assert_eq!(m.defined[0].diameter_mm, 10.0);
    }

    #[test]
    fn params_round_trip_in_every_mode() {
        for mode in [
            MetastasisMode::None,
            MetastasisMode::Random,
            MetastasisMode::Defined,
        ] {
            let mut p = PhantomParams::from_seed(3);
            p.metastases = Metastases {
                mode,
                random: RandomMetastases {
                    count: 7,
                    seed: 99,
                    ..RandomMetastases::default()
                },
                defined: vec![Metastasis::default()],
                edema_scale: 0.5,
            };
            let json = serde_json::to_string(&p).unwrap();
            assert_eq!(serde_json::from_str::<PhantomParams>(&json).unwrap(), p);
        }
        // A recipe from before plan 60 has no lesions.
        let old: PhantomParams = serde_json::from_str(r#"{"seed": 7, "version": 5}"#).unwrap();
        assert_eq!(old.metastases.mode, MetastasisMode::None);
        assert_eq!(old.version, super::super::ANATOMY_VERSION);
    }

    /// A defined lesion labels `gtv1` at its centre, has about a sphere's
    /// volume at 1 mm, and its oedema lies in white matter only.
    #[test]
    fn lesions_and_oedema_render() {
        use crate::{CtParams, CtRenderer, Grid};
        let lesion = Metastasis {
            center_mm: [30.0, -30.0, 30.0],
            diameter_mm: 22.0,
            hemorrhagic: false,
            edema_mm: Some(12.0),
        };
        let p = PhantomParams {
            metastases: Metastases {
                mode: MetastasisMode::Defined,
                defined: vec![lesion.clone()],
                ..Metastases::default()
            },
            ..PhantomParams::default()
        };
        let a = Anatomy::build(&p);
        assert!(a.warnings().is_empty(), "{:?}", a.warnings());
        let t = a.tree();
        let key = |q: Vec3| {
            t.info(t.label_at(q))
                .map_or("outside".into(), |i| i.key.clone())
        };
        let c = Vec3::from(lesion.center_mm);
        // 22 mm: a necrotic core.
        assert_eq!(key(c), "gtv1_core");
        assert_eq!(key(c + Vec3::X * 8.0), "gtv1");

        let l = &a.lesions()[0];
        let region = edema_box(l, 1.0).grow(2.0);
        let grid = Grid::iso(&region, 1.0);
        let out = CtRenderer::new(CtParams::default())
            .render(&a, &grid, None)
            .unwrap();
        let id = |k: &str| a.structures().iter().find(|s| s.key == k).unwrap().id;
        let (gtv, core, edema) = (id("gtv1"), id("gtv1_core"), id("edema"));
        let voxels = out
            .labels
            .data
            .iter()
            .filter(|v| **v == gtv || **v == core)
            .count() as f64;
        let sphere = 4.0 / 3.0 * std::f64::consts::PI * 11.0f64.powi(3);
        assert!((voxels / sphere - 1.0).abs() < 0.1, "{voxels} vs {sphere}");
        let mut oedema = 0;
        for k in 0..grid.nz() {
            for j in 0..grid.ny() {
                for i in 0..grid.nx() {
                    if out.labels.get(i, j, k) != edema {
                        continue;
                    }
                    oedema += 1;
                    let q = grid
                        .voxel_to_world(glam::DVec3::new(i as f64, j as f64, k as f64))
                        .as_vec3();
                    assert!(q.distance(c) <= 11.0 + 12.0 + 3.0, "oedema at {q}");
                }
            }
        }
        assert!(oedema > 1000, "{oedema} oedema voxels");
        // Never in cortex or ventricles: the oedema's parent is the white
        // matter, so its voxels can only be where the white matter is.
        let info = a.tree().info(edema).unwrap();
        assert_eq!(
            a.tree().info(info.parent.unwrap()).unwrap().key,
            "white_matter"
        );
        // Next to the lesion, along x, the cortex stays grey matter: walk out
        // until the brain surface and expect no oedema in the last mm.
        let mut last = String::new();
        for s in 0..400 {
            let q = c + Vec3::X * (s as f32 * 0.25);
            let k = key(q);
            if k == "outside" || k == "intracranial" || k == "skull" {
                break;
            }
            if k != "sulci" {
                last = k;
            }
        }
        assert_eq!(last, "brain", "the cortex is not oedematous");
        let hu = |k: &str| {
            let id = id(k);
            let (s, n) = out
                .hu
                .data
                .iter()
                .zip(&out.labels.data)
                .filter(|(_, l)| **l == id)
                .fold((0.0f64, 0usize), |(s, n), (h, _)| (s + *h as f64, n + 1));
            s / n as f64
        };
        assert!(hu("edema") < hu("white_matter") - 4.0);
        assert!(hu("gtv1_core") < hu("gtv1") - 10.0);
    }
}
