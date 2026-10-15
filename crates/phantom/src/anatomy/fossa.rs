//! The central skull base and the posterior fossa (plan-58 P6): pituitary,
//! optic chiasm and tracts in the suprasellar cistern; tentorium, brainstem,
//! fourth ventricle, cerebellum with its folia (plan-59 §3.7), and the
//! cisterns around them.
//!
//! The posterior fossa is the region [`posterior_fossa`] bounds: inside it
//! the brain hull holds brainstem and cerebellum, outside it the cerebrum.
//! Whatever of it neither claims is CSF (cisterns, the gap under the
//! tentorium).

use std::sync::Arc;

use glam::Vec3;

use super::PhantomParams;
use super::brain::{Landmark, Pattern, Sulci, White, cached, pattern_id};
use super::head::{Frame, posterior_fossa, posterior_fossa_parts};
use crate::noise::NoiseSpec;
use crate::sdf::Sdf;
use crate::tissue::Tissue;
use crate::tree::Node;

const C_CHIASM: [u8; 3] = [255, 230, 0];
const C_PITUITARY: [u8; 3] = [255, 120, 180];
const C_BRAINSTEM: [u8; 3] = [140, 90, 255];
const C_CEREBELLUM: [u8; 3] = [90, 200, 255];

/// Under the intracranial cavity, ahead of the brain: they sit in CSF and
/// along the brain's base, and win over both.
pub(super) fn sellar(f: &Frame) -> Vec<Node> {
    let tracts = Sdf::tube(&[
        (f.at(5.0, -7.0, -18.0), 2.0),
        (f.at(14.0, 2.0, -14.0), 2.0),
        (f.at(21.0, 12.0, -8.0), 1.7),
    ])
    .mirror_x();
    vec![
        Node::new(
            "optic_chiasm",
            "OpticChiasm",
            Tissue::WhiteMatter,
            Sdf::ellipsoid(f.at(0.0, -9.0, -19.0), f.at(8.0, 4.0, 2.2)),
        )
        .tg263(C_CHIASM),
        Node::new("optic_tracts", "Optic tracts", Tissue::WhiteMatter, tracts),
        Node::new(
            "pituitary",
            "Pituitary",
            Tissue::SoftTissue,
            pituitary_fossa(f).offset(-1.0),
        )
        .tg263(C_PITUITARY),
    ]
}

/// The hypophyseal fossa of the sella turcica; the cavity includes it.
pub(super) fn pituitary_fossa(f: &Frame) -> Sdf {
    Sdf::ellipsoid(f.at(0.0, -6.0, -25.0), f.at(7.0, 6.0, 4.5))
}

/// The brainstem: midbrain with the cerebral peduncles, pons, medulla.
pub(super) fn brainstem(f: &Frame) -> Sdf {
    Sdf::tube(&[
        (f.at(0.0, 22.0, -4.0), 9.0),
        (f.at(0.0, 24.0, -12.0), 10.5),
        (f.at(0.0, 26.0, -22.0), 10.5),
        (f.at(0.0, 28.0, -36.0), 9.0),
        (f.at(0.0, 32.0, -50.0), 7.0),
        (f.at(0.0, 35.0, -62.0), 6.0),
    ])
    .smooth_union(
        Sdf::ellipsoid(f.at(0.0, 24.0, -28.0), f.at(15.0, 9.5, 10.0)),
        4.0,
    )
    .smooth_union(
        Sdf::ellipsoid(f.at(0.0, 18.0, -6.0), f.at(13.0, 8.0, 6.0)),
        4.0,
    )
}

/// Cerebellar folia: concentric lamellae around the fastigium, a few mm
/// deep, with the primary and horizontal fissures cut deeper.
struct Folia {
    id: u64,
    center: Vec3,
    period: f32,
    halfwidth: f32,
    depth: f32,
    /// Relative depth variation, so some folia reach deeper: the branches
    /// of the arbor vitae.
    depth_noise: NoiseSpec,
    depth_var: f32,
    warp: NoiseSpec,
    warp_mm: f32,
    fissures: Vec<Landmark>,
    reach: f32,
    exact_below: f32,
}

impl Folia {
    fn exact(&self, p: Vec3, hull: f32) -> f32 {
        let depth = -hull;
        let reach = depth - self.depth * (1.0 + self.depth_var);
        let mut s = if reach >= self.exact_below {
            reach
        } else {
            let r = (p - self.center).length() + self.warp_mm * self.warp.sample(p);
            let x = r / self.period;
            let to_sheet = (x - x.floor() - 0.5).abs() * self.period;
            let d = self.depth * (1.0 + self.depth_var * self.depth_noise.sample(p));
            (to_sheet - self.halfwidth).max(depth - d)
        };
        let pm = Vec3::new(p.x.abs(), p.y, p.z);
        for l in &self.fissures {
            if l.region_box.outside_distance(pm) < s {
                s = s.min(l.eval(pm, depth).0);
            }
        }
        s
    }
}

impl Pattern for Folia {
    fn lower_bound(&self, _p: Vec3, hull: f32) -> f32 {
        -hull - self.reach
    }

    fn value(&self, p: Vec3, hull: f32) -> f32 {
        cached(self.id, p, hull, || self.exact(p, hull))
    }

    fn depth_needed(&self) -> f32 {
        self.reach + self.exact_below + 2.0
    }

    fn lipschitz(&self, hull_l: f32) -> f32 {
        let sheet = 1.0 + self.warp_mm * self.warp.lipschitz();
        let band = hull_l + self.depth * self.depth_var * self.depth_noise.lipschitz();
        self.fissures
            .iter()
            .map(Landmark::lipschitz)
            .fold(sheet.max(band), f32::max)
    }
}

fn folia(f: &Frame, p: &PhantomParams, region: &Sdf) -> Folia {
    let seed = p.texture_seed(0xF011A);
    let depth = 9.0;
    let fissures = vec![
        // Horizontal fissure, round the hemispheres' lateral and posterior
        // edge.
        Landmark::new(
            f.at(0.0, 60.0, -32.0),
            Vec3::new(0.0, -0.25, 1.0),
            0.6,
            Some(14.0),
            region.clone(),
            seed ^ 0x40,
        ),
        // Primary fissure: in front of it the anterior lobe.
        Landmark::new(
            f.at(0.0, 42.0, -10.0),
            Vec3::new(0.0, 1.0, 0.7),
            0.6,
            Some(12.0),
            region.clone(),
            seed ^ 0x41,
        ),
    ];
    let reach = fissures
        .iter()
        .filter_map(|l| l.depth)
        .fold(depth * 1.5, f32::max);
    Folia {
        id: pattern_id(),
        center: f.at(0.0, 38.0, -34.0),
        period: p.cortex.folia_period_mm,
        halfwidth: 0.25,
        depth,
        depth_noise: NoiseSpec::fbm(seed, 1.0 / 12.0, 2),
        depth_var: 0.5,
        warp: NoiseSpec::fbm(seed ^ 0x77, 1.0 / 18.0, 2),
        warp_mm: 5.0,
        fissures,
        reach,
        exact_below: CEREBELLAR_CORTEX_MM,
    }
}

/// The cerebellar cortex is thin: about a millimetre.
const CEREBELLAR_CORTEX_MM: f32 = 0.9;

/// The cerebellum's outline, the tentorium and the cisterns: the tree's
/// shapes, and what metastases keep to or clear of.
pub(super) struct Fossa {
    pub(super) cerebellum: Sdf,
    pub(super) tentorium: Sdf,
    pub(super) cisterns: Sdf,
    pub(super) magna: Sdf,
    pub(super) ventricle_4: Sdf,
}

impl Fossa {
    pub(super) fn new(f: &Frame) -> Self {
        let (pf, channel) = posterior_fossa_parts(f);
        let stem = brainstem(f);
        // Dura over the posterior fossa's roof, open round the brainstem
        // (tentorial notch). 2.2 mm, so it survives a 2 mm grid.
        let tentorium = pf
            .clone()
            .shell(1.1)
            .intersect(Sdf::half_space(Vec3::NEG_Z, -f.at(0.0, 0.0, -22.0).z))
            .subtract(channel.offset(3.0));
        // CSF spaces: the suprasellar cistern above the sella; the cisterna
        // magna behind the medulla, under the cerebellum.
        let cisterns = Sdf::ellipsoid(f.at(0.0, -6.0, -16.0), f.at(14.0, 12.0, 6.0));
        let magna = Sdf::ellipsoid(f.at(0.0, 56.0, -50.0), f.at(13.0, 12.0, 7.0));
        // Behind the brainstem, attached to it (the fourth ventricle, carved
        // first, lies between them); in front of the brainstem only CSF.
        let cerebellum = pf
            .offset(-1.8)
            .subtract(stem.offset(0.8))
            .subtract(Sdf::ellipsoid(
                f.at(0.0, 10.0, -30.0),
                f.at(22.0, 16.0, 40.0),
            ))
            .subtract(magna.clone());
        Self {
            cerebellum,
            tentorium,
            cisterns,
            magna,
            ventricle_4: Sdf::ellipsoid(f.at(0.0, 39.0, -38.0), f.at(7.0, 3.5, 7.0)),
        }
    }
}

/// Under the brain, ahead of the cerebral sulci and white matter, in this
/// order. `edema` is the metastases' oedema, if any (plan-60 §5.1).
pub(super) fn infratentorial(f: &Frame, p: &PhantomParams, edema: Option<Sdf>) -> Vec<Node> {
    let (pf, _) = posterior_fossa_parts(f);
    let stem = brainstem(f);
    let Fossa {
        cerebellum,
        tentorium,
        cisterns,
        magna,
        ventricle_4,
    } = Fossa::new(f);
    let folia: Arc<dyn Pattern> = Arc::new(folia(f, p, &pf));
    // The posterior fossa is one container, its own label the CSF round
    // brainstem and cerebellum: a point of the cerebrum pays for one test,
    // not for every structure in it.
    vec![
        Node::new("cisterns", "Suprasellar cistern", Tissue::Csf, cisterns),
        Node::new(
            "tentorium",
            "Tentorium cerebelli",
            Tissue::Fibrous,
            tentorium,
        ),
        Node::new(
            "infratentorial_csf",
            "Posterior fossa CSF",
            Tissue::Csf,
            posterior_fossa(f),
        )
        .children([
            Node::new("cisterna_magna", "Cisterna magna", Tissue::Csf, magna),
            Node::new("ventricle_4", "Fourth ventricle", Tissue::Csf, ventricle_4),
            Node::new("brainstem", "Brainstem", Tissue::WhiteMatter, stem).tg263(C_BRAINSTEM),
            Node::new("cerebellum", "Cerebellum", Tissue::GrayMatter, cerebellum)
                .tg263(C_CEREBELLUM)
                .children([
                    Node::field(
                        "folia",
                        "Cerebellar sulci",
                        Tissue::Csf,
                        Arc::new(Sulci(folia.clone())),
                    ),
                    Node::field(
                        "cerebellar_wm",
                        "Cerebellar white matter",
                        Tissue::WhiteMatter,
                        Arc::new(White {
                            pattern: folia,
                            t: CEREBELLAR_CORTEX_MM,
                        }),
                    )
                    // Counted into the cerebral oedema's ROI: one `Edema`.
                    .children(edema.map(|sdf| {
                        Node::new("edema_cerebellum", "Edema", Tissue::Edema, sdf).part_of("edema")
                    })),
                ]),
        ]),
    ]
}
