//! The cerebrum (plan-58 P5, plan-59 steps 1–5): a smooth brain hull with
//! sulci carved into it, the grey/white split that follows them, the
//! ventricles, deep grey matter, hippocampi and the falx.
//!
//! The sulci are thin sheets (plan-59 §3.1). Inside the outer `depth` mm of
//! the hull, a domain-warped noise pattern is evaluated at the point pushed
//! out to the surface along the ray from [`FOLD_CENTER`], so its zero set
//! makes walls that run straight in from the surface. Landmark sulci
//! (interhemispheric, Sylvian, central, parieto-occipital, calcarine) are
//! explicit sheets; the noise is suppressed next to them so they stay
//! legible. Grey matter is everything within `t` of the surface or of a
//! sulcus, which gives white-matter fingers into every gyrus (plan-59 §3.5).
//! The posterior fossa is left smooth: cerebellum and brainstem are P6.

use std::sync::Arc;

use glam::Vec3;

use super::PhantomParams;
use super::head::{Frame, posterior_fossa};
use super::metastases::{self, Lesion};
use crate::aabb::Aabb;
use crate::noise::{NoiseSpec, PERLIN_GRADIENT_BOUND, perlin};
use crate::sdf::Sdf;
use crate::tissue::Tissue;
use crate::tree::{Field, Node};

const C_BRAIN: [u8; 3] = [255, 160, 200];
const C_VENTRICLES: [u8; 3] = [60, 140, 255];
const C_HIPPOCAMPUS: [u8; 3] = [255, 200, 0];

/// Where the fold pattern is projected from (average head).
const FOLD_CENTER: Vec3 = Vec3::new(0.0, 8.0, 12.0);

/// Average typical `|∇ perlin|` in lattice units: the noise value divided by
/// it is about the distance to its zero set, in lattice units.
const PERLIN_TYPICAL_GRADIENT: f32 = 1.2;

/// Everything about the folding that varies between phantoms
/// ([`PhantomParams::cortex`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CortexParams {
    /// Distance between neighbouring filler sulci, mm.
    pub gyral_period_mm: f32,
    /// How much the pattern meanders (domain warp, in pattern periods).
    pub warp: f32,
    /// Stretch along anterior–posterior: gyri tend to run front to back.
    pub anisotropy: f32,
    /// Depth of the filler sulci below the surface, mm.
    pub sulcal_depth_mm: f32,
    /// Half the width of a sulcus at the surface and at its fundus, mm.
    /// Wider with atrophy.
    pub sulcal_halfwidth_mm: [f32; 2],
    /// Depth of the Sylvian fissure down to the insula, mm.
    pub sylvian_depth_mm: f32,
    /// Anterior–posterior shift of the central sulcus, mm.
    pub central_shift_mm: f32,
    /// Distance between cerebellar folia, mm.
    pub folia_period_mm: f32,
}

impl Default for CortexParams {
    fn default() -> Self {
        Self {
            gyral_period_mm: 14.0,
            warp: 0.5,
            anisotropy: 0.35,
            sulcal_depth_mm: 12.0,
            sulcal_halfwidth_mm: [0.9, 0.35],
            sylvian_depth_mm: 26.0,
            central_shift_mm: 0.0,
            folia_period_mm: 3.5,
        }
    }
}

impl CortexParams {
    pub(super) fn draw(u: &mut impl FnMut(f32, f32) -> f32) -> Self {
        let w = u(0.75, 1.05);
        Self {
            gyral_period_mm: u(12.0, 17.0),
            warp: u(0.35, 0.65),
            anisotropy: u(0.2, 0.5),
            sulcal_depth_mm: u(10.0, 14.0),
            sulcal_halfwidth_mm: [w, 0.35 * w],
            sylvian_depth_mm: u(23.0, 29.0),
            central_shift_mm: u(-6.0, 6.0),
            folia_period_mm: u(3.0, 4.2),
        }
    }
}

/// One landmark sulcus: the sheet `normal · (p − point) + wobble = 0`,
/// `halfwidth` thick, cut to `region` and, if given, to `depth` mm below
/// the brain surface. Built on the left; evaluated at `(|x|, y, z)`.
pub(super) struct Landmark {
    point: Vec3,
    normal: Vec3,
    wobble: NoiseSpec,
    wobble_mm: f32,
    halfwidth: f32,
    pub(super) depth: Option<f32>,
    region: Sdf,
    pub(super) region_box: Aabb,
}

impl Landmark {
    pub(super) fn new(
        point: Vec3,
        normal: Vec3,
        halfwidth: f32,
        depth: Option<f32>,
        region: Sdf,
        seed: u32,
    ) -> Self {
        Self {
            point,
            normal: normal.normalize(),
            wobble: NoiseSpec::fbm(seed, 1.0 / 14.0, 2),
            wobble_mm: 3.5,
            halfwidth,
            depth,
            region_box: region.bbox(),
            region,
        }
    }

    /// A sheet through the segment `a`–`b` on the surface, its walls along
    /// `radial` (into the brain) or, for medial sulci, along `x`.
    fn along(
        a: Vec3,
        b: Vec3,
        across: Vec3,
        halfwidth: f32,
        depth: Option<f32>,
        radius: f32,
        seed: u32,
    ) -> Self {
        let normal = (b - a).cross(across);
        Self::new(
            a,
            normal,
            halfwidth,
            depth,
            Sdf::capsule(a, b, radius),
            seed,
        )
    }

    pub(super) fn lipschitz(&self) -> f32 {
        1.0 + self.wobble_mm * self.wobble.lipschitz()
    }

    /// The sulcus' value at `pm` (already mirrored), `depth` mm below the
    /// surface; also the unsigned offset from the sheet and the region's
    /// value, for suppressing other sulci next to it.
    pub(super) fn eval(&self, pm: Vec3, depth: f32) -> (f32, f32, f32) {
        let region = self.region.eval(pm);
        let offset =
            (self.normal.dot(pm - self.point) + self.wobble_mm * self.wobble.sample(pm)).abs();
        let mut v = (offset - self.halfwidth).max(region);
        if let Some(d) = self.depth {
            v = v.max(depth - d);
        }
        (v, offset, region)
    }
}

/// The share of [`Folding::analytic_lipschitz`] the culling uses. The
/// analytic bound multiplies worst cases that never coincide (Perlin's
/// gradient bound, the warp's, the projection's); sampled gradients stay
/// below 0.29 of it (seeds 0–7, 25 000 points each in the folded band), so
/// 0.45 leaves a margin of 1.6. `the_sulcal_lipschitz_bound_holds` keeps it
/// honest. Like `PERLIN_GRADIENT_BOUND`, this is a measured bound; with the
/// full product, the culling gave up on most of the cortex and a Head CT
/// took 100 s instead of 60.
const FILLER_TIGHTNESS: f32 = 0.45;

/// The sulcal pattern of one brain.
struct Folding {
    /// Unique per folding, for [`sulci_cached`](Self::sulci_cached).
    id: u64,
    /// Values below this are exact (the cortex thickness: the white matter
    /// needs to know where the sulci are closer than that).
    exact_below: f32,
    center: Vec3,
    seed: u32,
    /// Pattern lattice units per mm along each axis.
    stretch: Vec3,
    warp: f32,
    /// mm per lattice unit at the typical gradient: `|P| · scale` is about
    /// the distance to a sulcus' midline.
    scale: f32,
    /// `scale` times the gradient bound: the filler sheet's Lipschitz factor
    /// in pattern space.
    sheet_l: f32,
    depth: f32,
    halfwidth: [f32; 2],
    /// Closest the projection gets to `center` (clamped below).
    r_min: f32,
    fissure_halfwidth: f32,
    /// The midline the fissure follows meanders by this much.
    midline: NoiseSpec,
    midline_mm: f32,
    /// The interhemispheric fissure stops at the corpus callosum: nothing
    /// inside this.
    deep_core: Sdf,
    /// Posterior fossa: no folding here (P6).
    infra: Sdf,
    infra_box: Aabb,
    /// Basal ganglia, thalami, hypothalamus: deep, but within sulcal reach
    /// of the base of the brain. No folding here either.
    deep: Sdf,
    deep_box: Aabb,
    landmarks: Vec<Landmark>,
    /// Filler sulci keep this far from a landmark.
    suppress_mm: f32,
    /// Every sulcus lies within this depth of the surface …
    reach: f32,
    landmark_l: f32,
}

impl Folding {
    /// A lower bound on the sulci's value, and cheap: a point deeper than
    /// every sulcus reaches and outside every medial region can be in none.
    fn lower_bound(&self, p: Vec3, hull: f32) -> f32 {
        let pm = Vec3::new(p.x.abs(), p.y, p.z);
        let mut lb = (-hull - self.reach).min(pm.x - self.midline_mm - self.fissure_halfwidth);
        for l in self.landmarks.iter().filter(|l| l.depth.is_none()) {
            lb = lb.min(l.region_box.outside_distance(pm));
        }
        lb
    }

    /// The sulci's value (negative inside a sulcus): exact where it is
    /// below `exact_below`, elsewhere a lower bound that is not.
    fn sulci(&self, p: Vec3, hull: f32, exact_below: f32) -> f32 {
        let depth = -hull;
        let pm = Vec3::new(p.x.abs(), p.y, p.z);
        // Away from the midline the corpus callosum cannot matter: the
        // fissure term is then at least `exact_below` (its plain slab value
        // is a lower bound), and the suppression term is below every filler
        // value (≥ −halfwidth), so neither needs the exact core.
        // The fissure meanders by up to `midline_mm`, so `pm.x − midline_mm`
        // is a lower bound on the distance from it.
        let near = pm.x - self.midline_mm;
        let near_midline = near - self.fissure_halfwidth < exact_below
            || self.suppress_mm - near > -1.5 * self.halfwidth[0].max(self.halfwidth[1]);
        let (mut s, mut suppress) = if near_midline {
            let dx = (p.x - self.midline_x(p)).abs();
            let core = self.deep_core.eval(p);
            (
                (dx - self.fissure_halfwidth).max(-core),
                (self.suppress_mm - dx).min(core),
            )
        } else {
            (near - self.fissure_halfwidth, self.suppress_mm - near)
        };
        for l in &self.landmarks {
            if l.region_box.outside_distance(pm) > self.suppress_mm.max(s) {
                continue;
            }
            let (v, offset, region) = l.eval(pm, depth);
            s = s.min(v);
            suppress = suppress.max((self.suppress_mm - offset).min(-region));
        }
        s = s.min(self.filler(p, depth, exact_below).max(suppress));
        // −mask ≤ −(distance to its box): no effect unless that is above s.
        for (mask, mask_box) in [(&self.infra, &self.infra_box), (&self.deep, &self.deep_box)] {
            if -mask_box.outside_distance(p) > s {
                s = s.max(-mask.eval(p));
            }
        }
        s
    }

    /// Where the meandering midline is at `p`'s height and depth.
    fn midline_x(&self, p: Vec3) -> f32 {
        self.midline_mm * self.midline.sample(Vec3::new(0.0, p.y, p.z))
    }

    /// [`sulci`](Self::sulci) exact below `exact_below`, remembering the last
    /// point per thread: the sulcal CSF and the white matter ask for the
    /// same point one after the other.
    fn sulci_cached(&self, p: Vec3, hull: f32) -> f32 {
        cached(self.id, p, hull, || self.sulci(p, hull, self.exact_below))
    }

    /// The noise sulci; below their depth only a lower bound once that is
    /// at least `exact_below`.
    fn filler(&self, p: Vec3, depth: f32, exact_below: f32) -> f32 {
        let band = depth - self.depth;
        if band >= exact_below {
            return band;
        }
        let rel = p - self.center;
        let r = rel.length().max(self.r_min);
        let d = depth.clamp(0.0, self.depth);
        let q = p + rel * (d / r);
        let u = q * self.stretch;
        let w = Vec3::new(
            perlin(u * 0.5 + Vec3::new(17.3, 0.0, 0.0), self.seed ^ 0x51),
            perlin(u * 0.5 + Vec3::new(0.0, 41.7, 0.0), self.seed ^ 0x52),
            perlin(u * 0.5 + Vec3::new(0.0, 0.0, 73.1), self.seed ^ 0x53),
        ) * self.warp;
        let v = perlin(u + w, self.seed);
        let t = d / self.depth;
        let hw = self.halfwidth[0] + (self.halfwidth[1] - self.halfwidth[0]) * t;
        (v.abs() * self.scale - hw).max(band)
    }

    /// Lipschitz constant of [`sulci`](Self::sulci) for a hull with
    /// constant `hull_l`.
    fn lipschitz(&self, hull_l: f32) -> f32 {
        (self.analytic_lipschitz(hull_l) * FILLER_TIGHTNESS).max(self.exact_terms_lipschitz(hull_l))
    }

    /// The product of every factor's worst case: three to four times what
    /// the gradient ever reaches.
    fn analytic_lipschitz(&self, hull_l: f32) -> f32 {
        // q = p + d · rel / r: |∂q/∂p| ≤ 1 + |∇d| + d / r.
        let projection = 1.0 + hull_l + self.depth / self.r_min;
        let taper = (self.halfwidth[0] - self.halfwidth[1]).abs() / self.depth * hull_l;
        let filler = self.sheet_l * projection + taper;
        filler.max(self.landmark_l).max(hull_l).max(1.0)
    }

    /// Lipschitz constant of every term but the filler, which the measured
    /// tightness does not apply to.
    fn exact_terms_lipschitz(&self, hull_l: f32) -> f32 {
        let fissure = 1.0 + self.midline_mm * self.midline.lipschitz();
        fissure.max(self.landmark_l).max(hull_l).max(1.0)
    }
}

/// A pattern of sulci carved into a hull: the cerebral folding here, the
/// cerebellar folia in `fossa`.
pub(super) trait Pattern: Send + Sync {
    /// A cheap lower bound on the sulcal value, with Lipschitz constant at
    /// most `max(hull_l, 1)`.
    fn lower_bound(&self, p: Vec3, hull: f32) -> f32;
    /// The sulcal value (negative inside a sulcus): exact below the white
    /// matter's inset, a lower bound above it. May be cached per point.
    fn value(&self, p: Vec3, hull: f32) -> f32;
    /// Lipschitz constant of [`value`](Self::value).
    fn lipschitz(&self, hull_l: f32) -> f32;
    /// Below this depth the hull's exact value no longer matters.
    fn depth_needed(&self) -> f32;
}

impl Pattern for Folding {
    fn lower_bound(&self, p: Vec3, hull: f32) -> f32 {
        Folding::lower_bound(self, p, hull)
    }

    fn value(&self, p: Vec3, hull: f32) -> f32 {
        self.sulci_cached(p, hull)
    }

    fn lipschitz(&self, hull_l: f32) -> f32 {
        Folding::lipschitz(self, hull_l)
    }

    fn depth_needed(&self) -> f32 {
        self.reach + self.exact_below + 2.0
    }
}

/// The last value per thread and pattern: the sulcal CSF and the white
/// matter under the same hull ask for the same point one after the other.
pub(super) fn cached(id: u64, p: Vec3, hull: f32, compute: impl FnOnce() -> f32) -> f32 {
    thread_local! {
        static LAST: std::cell::Cell<(u64, [u32; 4], f32)> =
            const { std::cell::Cell::new((0, [0; 4], 0.0)) };
    }
    let key = [p.x.to_bits(), p.y.to_bits(), p.z.to_bits(), hull.to_bits()];
    LAST.with(|last| {
        let (last_id, k, v) = last.get();
        if last_id == id && k == key {
            return v;
        }
        let v = compute();
        last.set((id, key, v));
        v
    })
}

/// A fresh id for [`cached`].
pub(super) fn pattern_id() -> u64 {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The CSF in the sulci of a pattern.
pub(super) struct Sulci(pub(super) Arc<dyn Pattern>);

impl Field for Sulci {
    fn value(&self, p: Vec3, hull: f32, hull_l: f32) -> (f32, f32) {
        let lb = self.0.lower_bound(p, hull);
        if lb > 0.0 {
            return (lb, hull_l.max(1.0));
        }
        (self.0.value(p, hull), self.0.lipschitz(hull_l))
    }

    fn depth_needed(&self) -> f32 {
        self.0.depth_needed()
    }
}

/// White matter: deeper than `t` below the surface and `t` away from every
/// sulcus.
pub(super) struct White {
    pub(super) pattern: Arc<dyn Pattern>,
    pub(super) t: f32,
}

impl Field for White {
    fn value(&self, p: Vec3, hull: f32, hull_l: f32) -> (f32, f32) {
        let inset = hull + self.t;
        // max(inset, t − sulci) is just `inset` where even the sulci's
        // lower bound cannot make the second term larger.
        let lb = self.pattern.lower_bound(p, hull);
        if self.t - lb <= inset {
            return (inset, hull_l.max(1.0));
        }
        // Only whether `sulci < t` matters, and by how much.
        let s = self.pattern.value(p, hull);
        (inset.max(self.t - s), self.pattern.lipschitz(hull_l))
    }

    fn depth_needed(&self) -> f32 {
        self.pattern.depth_needed().max(self.t)
    }
}

/// The interhemispheric fissure stops here: corpus callosum, fornix and
/// diencephalon, as one ellipsoid.
fn deep_core(f: &Frame) -> Sdf {
    Sdf::ellipsoid(f.at(0.0, 2.0, -5.0), f.at(22.0, 38.0, 36.0))
}

/// Where the deep grey matter lies (see [`Folding::deep`]).
fn deep_nuclei_region(f: &Frame) -> Sdf {
    Sdf::ellipsoid(f.at(0.0, 4.0, 2.0), f.at(34.0, 36.0, 22.0))
}

fn folding(f: &Frame, p: &PhantomParams) -> Folding {
    let c = &p.cortex;
    let seed = p.texture_seed(0xC0E7);
    let center = FOLD_CENTER * f.s;
    let period = c.gyral_period_mm;
    let stretch = Vec3::new(1.0, 1.0 / (1.0 + c.anisotropy), 1.0) / period;
    // |∇_q P| ≤ PB · |stretch| · (1 + warp · PB · 0.5 · √3).
    let grad_bound = PERLIN_GRADIENT_BOUND
        * stretch.max_element()
        * (1.0 + c.warp * PERLIN_GRADIENT_BOUND * 0.5 * 3f32.sqrt());
    let scale = period / PERLIN_TYPICAL_GRADIENT;

    let radial = |v: Vec3| (v - center).normalize();
    // Sylvian fissure: rising towards the back, down to the insula.
    let sylvian = Landmark::new(
        f.at(50.0, 2.0, 2.0),
        Vec3::new(0.0, -0.45, 1.0),
        1.6,
        Some(c.sylvian_depth_mm),
        // Lateral of the insula only.
        Sdf::capsule(f.at(62.0, -18.0, -6.0), f.at(62.0, 22.0, 12.0), 22.0),
        seed ^ 0x5A1,
    );
    // Central sulcus: from the vertex down and forward to just above the
    // Sylvian fissure.
    let (ca, cb) = (
        f.at(3.0, 24.0 + c.central_shift_mm, 72.0),
        f.at(56.0, 4.0 + c.central_shift_mm, 26.0),
    );
    let central = Landmark::along(
        ca,
        cb,
        radial((ca + cb) / 2.0),
        0.9,
        Some(20.0),
        20.0,
        seed ^ 0xCE7,
    );
    // Medial: parieto-occipital and calcarine, walls perpendicular to the
    // midline.
    let parieto = Landmark::along(
        f.at(0.0, 56.0, 60.0),
        f.at(0.0, 76.0, 6.0),
        Vec3::X,
        1.0,
        None,
        12.0,
        seed ^ 0x9A0,
    );
    let calcarine = Landmark::along(
        f.at(0.0, 74.0, 6.0),
        f.at(0.0, 100.0, 10.0),
        Vec3::X,
        1.0,
        None,
        12.0,
        seed ^ 0xCA1,
    );
    let landmarks = vec![sylvian, central, parieto, calcarine];
    let landmark_l = landmarks
        .iter()
        .map(Landmark::lipschitz)
        .fold(1.0, f32::max);
    let reach = landmarks
        .iter()
        .filter_map(|l| l.depth)
        .fold(c.sulcal_depth_mm, f32::max);
    Folding {
        id: pattern_id(),
        exact_below: p.cortex_thickness_mm,
        center,
        seed,
        stretch,
        warp: c.warp,
        scale,
        sheet_l: scale * grad_bound,
        depth: c.sulcal_depth_mm,
        halfwidth: c.sulcal_halfwidth_mm,
        r_min: 30.0,
        fissure_halfwidth: 1.5 * c.sulcal_halfwidth_mm[0] / 0.9,
        midline: midline(p).0,
        midline_mm: midline(p).1,
        deep_core: deep_core(f),
        infra_box: posterior_fossa(f).bbox(),
        deep_box: deep_nuclei_region(f).bbox(),
        deep: deep_nuclei_region(f),
        infra: posterior_fossa(f),
        landmarks,
        suppress_mm: 4.0,
        reach,
        landmark_l,
    }
}

/// The meandering midline of the interhemispheric fissure and the falx: a
/// perfectly flat one would put an exact midsagittal slice wholly inside
/// them.
fn midline(p: &PhantomParams) -> (NoiseSpec, f32) {
    (NoiseSpec::fbm(p.texture_seed(0x1D), 1.0 / 40.0, 2), 8.0)
}

/// The falx cerebri: a sheet of dura in the interhemispheric fissure, from
/// the vault down to a free edge above the corpus callosum. 2.2 mm thick,
/// as it shows on CT, so it survives a 2 mm grid.
pub(super) fn falx(f: &Frame, p: &PhantomParams) -> Node {
    Node::new("falx", "Falx cerebri", Tissue::Fibrous, falx_shape(f, p))
}

pub(super) fn falx_shape(f: &Frame, p: &PhantomParams) -> Sdf {
    let (noise, mm) = midline(p);
    Sdf::rounded_box(
        f.at(0.0, 14.0, 20.0),
        Vec3::new(1.1, 95.0 * f.s.y, 70.0 * f.s.z),
        0.3,
    )
    .warp_x(noise, mm)
    .subtract(deep_core(f).offset(3.0))
    .subtract(posterior_fossa(f))
}

/// The shapes inside the cerebral white matter and the hippocampi: the
/// tree's nodes, and what metastases keep clear of.
pub(super) struct Deep {
    lateral: Sdf,
    third: Sdf,
    caudate: Sdf,
    lentiform: Sdf,
    thalamus: Sdf,
    hippocampus: [Sdf; 2],
}

impl Deep {
    pub(super) fn new(f: &Frame, p: &PhantomParams) -> Self {
        let vs = p.ventricle_scale;
        let at = |x: f32, y: f32, z: f32| f.at(x, y, z);
        let lateral = Sdf::tube(&[
            (at(9.0, -30.0, 14.0), 4.0 * vs),
            (at(10.0, -16.0, 18.0), 6.0 * vs),
            (at(11.0, 2.0, 21.0), 6.0 * vs),
            (at(17.0, 18.0, 18.0), 6.5 * vs),
            (at(24.0, 30.0, 12.0), 8.0 * vs),
            (at(20.0, 48.0, 8.0), 3.0 * vs),
        ])
        .union(Sdf::tube(&[
            (at(24.0, 30.0, 12.0), 6.0 * vs),
            (at(33.0, 16.0, -4.0), 3.5 * vs),
            (at(35.0, -6.0, -14.0), 2.5 * vs),
        ]))
        .mirror_x();
        let third = Sdf::rounded_box(
            at(0.0, 6.0, 4.0),
            Vec3::new(2.2 * vs, 11.0 * f.s.y, 8.0 * f.s.z),
            1.5,
        );
        let caudate = Sdf::ellipsoid(at(16.0, -16.0, 12.0), f.at(5.0, 9.0, 7.0))
            .smooth_union(
                Sdf::tube(&[(at(16.0, -8.0, 19.0), 3.5), (at(20.0, 12.0, 21.0), 2.0)]),
                3.0,
            )
            .mirror_x();
        let lentiform = Sdf::ellipsoid(at(27.0, -3.0, 1.0), f.at(6.0, 14.0, 9.0)).mirror_x();
        let thalamus = Sdf::ellipsoid(at(11.0, 12.0, 7.0), f.at(8.0, 14.0, 9.0)).mirror_x();
        let hippocampus = |m: f32| {
            Sdf::tube(&[
                (at(30.0 * m, -12.0, -21.0), 4.0),
                (at(31.0 * m, 4.0, -15.0), 4.5),
                (at(25.0 * m, 22.0, -3.0), 3.0),
            ])
        };
        Self {
            lateral,
            third,
            caudate,
            lentiform,
            thalamus,
            hippocampus: [hippocampus(1.0), hippocampus(-1.0)],
        }
    }

    /// Everything here as one shape.
    pub(super) fn union(&self) -> Sdf {
        Sdf::union_all([
            self.lateral.clone(),
            self.third.clone(),
            self.caudate.clone(),
            self.lentiform.clone(),
            self.thalamus.clone(),
            self.hippocampus[0].clone(),
            self.hippocampus[1].clone(),
        ])
    }
}

/// The brain hull: the intracranial cavity shrunk by the CSF layer.
pub(super) fn hull(f: &Frame, p: &PhantomParams) -> Sdf {
    super::head::cavity(f).offset(-p.csf_gap_mm)
}

/// The brain: hull, sulci, white matter and what lies in it.
/// It must be a child of the intracranial cavity: its hull is the cavity
/// inset by the CSF layer.
pub(super) fn brain(f: &Frame, p: &PhantomParams, lesions: &[Lesion]) -> Node {
    let folding: Arc<dyn Pattern> = Arc::new(folding(f, p));
    let deep = Deep::new(f, p);
    let [hippocampus_l, hippocampus_r] = deep.hippocampus;
    let (gtvs, edema) = metastases::nodes(lesions, p.metastases.edema_scale);

    // The cavity shrunk by the CSF layer; the intracranial node above has
    // just evaluated the cavity, so this costs nothing.
    Node::inset("brain", "Brain", Tissue::GrayMatter, p.csf_gap_mm)
        .tg263(C_BRAIN)
        // Metastases win over everything in the brain (plan-60 §5.1).
        .children(gtvs)
        .children([
            // Grey matter at the medial temporal surface: ahead of the
            // sulci, which must not cut through it, and of the white matter,
            // whose grey ribbon it would otherwise sink into.
            Node::new(
                "hippocampus_l",
                "Hippocampus_L",
                Tissue::GrayMatter,
                hippocampus_l,
            )
            .tg263(C_HIPPOCAMPUS),
            Node::new(
                "hippocampus_r",
                "Hippocampus_R",
                Tissue::GrayMatter,
                hippocampus_r,
            )
            .tg263(C_HIPPOCAMPUS),
        ])
        // Brainstem, cerebellum and the posterior fossa's CSF; the cerebral
        // sulci and white matter only get what they leave.
        .children(super::fossa::infratentorial(f, p, edema.clone()))
        .children([
            Node::field(
                "sulci",
                "Sulcal CSF",
                Tissue::Csf,
                Arc::new(Sulci(folding.clone())),
            ),
            Node::field(
                "white_matter",
                "White matter",
                Tissue::WhiteMatter,
                Arc::new(White {
                    pattern: folding,
                    t: p.cortex_thickness_mm,
                }),
            )
            .children([
                Node::new(
                    "ventricles_lat",
                    "Ventricles_Lat",
                    Tissue::Csf,
                    deep.lateral,
                )
                .roi(C_VENTRICLES),
                Node::new("ventricle_3", "Third ventricle", Tissue::Csf, deep.third),
                Node::new(
                    "caudate",
                    "Caudate nuclei",
                    Tissue::DeepGrayMatter,
                    deep.caudate,
                ),
                Node::new(
                    "lentiform",
                    "Lentiform nuclei",
                    Tissue::DeepGrayMatter,
                    deep.lentiform,
                ),
                Node::new("thalamus", "Thalami", Tissue::DeepGrayMatter, deep.thalamus),
            ])
            // Last: the ventricles and deep nuclei win over it.
            .children(edema.map(|sdf| {
                Node::new("edema", "Edema", Tissue::Edema, sdf).roi(metastases::C_EDEMA)
            })),
        ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::SplitMix64;

    /// The sampled gradient of the exact sulcal function in the folded band
    /// stays well inside the bound the culling uses.
    #[test]
    fn the_sulcal_lipschitz_bound_holds() {
        let mut worst = 0.0f32;
        for seed in 0..8 {
            let p = PhantomParams::from_seed(seed);
            let f = Frame {
                s: Vec3::from(p.head_scale),
            };
            let fold = folding(&f, &p);
            let hull = super::super::head::cavity_for_tests(&f).offset(-p.csf_gap_mm);
            let s = |q: Vec3| fold.sulci(q, hull.eval(q), f32::INFINITY);
            let mut rng = SplitMix64::new(seed);
            let mut n = 0;
            while n < 25_000 {
                let q = Vec3::new(
                    rng.range_f32(-70.0, 70.0),
                    rng.range_f32(-75.0, 100.0),
                    rng.range_f32(-40.0, 80.0),
                );
                let h = hull.eval(q);
                if !(-fold.reach - 2.0..0.0).contains(&h) {
                    continue;
                }
                n += 1;
                let e = 1e-2;
                let g = Vec3::new(
                    s(q + Vec3::X * e) - s(q - Vec3::X * e),
                    s(q + Vec3::Y * e) - s(q - Vec3::Y * e),
                    s(q + Vec3::Z * e) - s(q - Vec3::Z * e),
                ) / (2.0 * e);
                worst = worst.max(g.length() / fold.lipschitz(1.0));
            }
        }
        assert!(worst < 0.8, "sampled gradient reaches {worst} of the bound");
    }
}
