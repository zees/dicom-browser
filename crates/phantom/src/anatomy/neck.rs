//! The neck (plan-58 P7): cervical spine with discs, spinal canal and cord;
//! pharynx, larynx, trachea and oesophagus; carotid, vertebral and jugular
//! vessels; parotid, submandibular and thyroid glands; the neck muscles,
//! with fat filling every space they leave.
//!
//! Levels (average head, mm from the AC–PC midpoint): foramen magnum −64,
//! atlas −79, axis body −103, then one level every 18.5 mm down to C7 at
//! −196, and T1–T3 below it, so a field of view down to −250 mm is filled.
//! The hyoid sits at C3, the thyroid cartilage at C4–C5, the cricoid at C6,
//! where the oesophagus and the trachea begin.

use std::sync::Arc;

use glam::{Affine3A, Quat, Vec3};

use super::PhantomParams;
use super::head::{Frame, elliptic_cylinder, plane};
use crate::sdf::Sdf;
use crate::tissue::Tissue;
use crate::tree::{Field, Node};

const C_VERTEBRA: [u8; 3] = [220, 200, 140];
const C_CANAL: [u8; 3] = [120, 200, 255];
const C_CORD: [u8; 3] = [255, 255, 0];
const C_CAROTID: [u8; 3] = [255, 30, 30];
const C_JUGULAR: [u8; 3] = [60, 90, 255];
const C_VERTEBRAL: [u8; 3] = [255, 110, 110];
const C_LARYNX: [u8; 3] = [0, 160, 255];
const C_TRACHEA: [u8; 3] = [130, 255, 255];
const C_ESOPHAGUS: [u8; 3] = [255, 160, 90];
const C_CONSTRICTOR: [u8; 3] = [200, 90, 160];
const C_THYROID: [u8; 3] = [255, 60, 160];
const C_PAROTID: [u8; 3] = [0, 230, 120];
const C_SUBMANDIBULAR: [u8; 3] = [140, 230, 60];
const C_HYOID: [u8; 3] = [230, 210, 160];

/// The lowest point anything here reaches (average head), well below the
/// lowest field of view the form allows.
const BOTTOM: f32 = -340.0;

pub(super) struct Neck {
    /// Oro- and laryngopharynx: air that carves everything after it, like
    /// the nasal cavity.
    pub airway: Sdf,
    /// The skin of the neck, blended into the head's envelope.
    pub surface: Sdf,
    /// The spinal canal: ahead of the intracranial cavity, so the cord
    /// continues the medulla below the foramen magnum.
    pub canal: Node,
    /// The vessels, ahead of the skull: they cut their own foramina.
    pub vessels: Vec<Node>,
    /// Everything else, after the oral cavity, ending with the fat that
    /// fills what the rest leaves.
    pub rest: Vec<Node>,
}

/// Interpolate `(z, value)` pairs ordered from top to bottom; constant
/// beyond either end.
fn along_z(table: &[(f32, f32)], z: f32) -> f32 {
    let (top, bottom) = (table[0], table[table.len() - 1]);
    if z >= top.0 {
        return top.1;
    }
    if z <= bottom.0 {
        return bottom.1;
    }
    let i = table.iter().position(|&(tz, _)| tz < z).unwrap();
    let (a, b) = (table[i - 1], table[i]);
    a.1 + (b.1 - a.1) * (z - a.0) / (b.0 - a.0)
}

/// `y` of the vertebral body centres: the cervical lordosis, then the
/// start of the thoracic kyphosis.
fn spine_y(z: f32) -> f32 {
    along_z(
        &[
            (-75.0, 19.0),
            (-103.0, 17.0),
            (-122.0, 14.5),
            (-141.0, 12.5),
            (-160.0, 12.0),
            (-178.0, 13.5),
            (-196.0, 16.5),
            (-216.0, 21.0),
            (-238.0, 26.0),
            (-260.0, 31.0),
            (BOTTOM, 45.0),
        ],
        z,
    )
}

/// `y` of the spinal canal's centre: behind the bodies, which grow deeper
/// in the thoracic spine.
fn canal_y(z: f32) -> f32 {
    spine_y(z) + 16.0 + (-196.0 - z).max(0.0) * 0.04
}

/// A tube with an oval (stadium) cross-section through
/// `(centre, half width, half depth)` stations: one rounded box per pair,
/// blended. For tubes that run mostly along `z`.
fn flat_tube(stations: &[(Vec3, f32, f32)], k: f32) -> Sdf {
    let parts = stations.windows(2).map(|w| {
        let ((a, ax, ay), (b, bx, by)) = (w[0], w[1]);
        let (hx, hy) = ((ax + bx) / 2.0, (ay + by) / 2.0);
        let r = hx.min(hy);
        Sdf::rounded_box(
            (a + b) / 2.0,
            Vec3::new(hx, hy, (a.z - b.z).abs() / 2.0 + r),
            r,
        )
    });
    smooth_union_all(parts.collect(), k)
}

/// A balanced tree of smooth unions, so the bounding boxes can skip whole
/// branches.
fn smooth_union_all(mut parts: Vec<Sdf>, k: f32) -> Sdf {
    match parts.len() {
        0 => Sdf::union_all([]),
        1 => parts.pop().unwrap(),
        n => {
            let right = parts.split_off(n / 2);
            smooth_union_all(parts, k).smooth_union(smooth_union_all(right, k), k)
        }
    }
}

/// `(x, y, z, radius)` stations of the average head as a tube.
fn tube(f: &Frame, points: &[[f32; 4]]) -> Sdf {
    let pts: Vec<(Vec3, f32)> = points
        .iter()
        .map(|&[x, y, z, r]| (f.at(x, y, z), r))
        .collect();
    Sdf::tube(&pts)
}

/// The same stations on the right side.
fn mirrored(points: &[[f32; 4]]) -> Vec<[f32; 4]> {
    points.iter().map(|&[x, y, z, r]| [-x, y, z, r]).collect()
}

/// The neck radius the soft tissue and viscera are written for, mm.
pub(super) const NOMINAL_RADIUS_MM: f32 = 57.0;
/// Above this the neck meets the skull base and the jaw and is not scaled.
const SCALE_FROM_Z: f32 = -85.0;
/// From here down (the hyoid) the neck is scaled fully.
const SCALE_FULL_Z: f32 = -125.0;

/// The neck's girth. Its soft tissue and viscera are written for a neck of
/// [`NOMINAL_RADIUS_MM`]; another [`PhantomParams::neck_radius_mm`] scales
/// them in x and y about the spine axis (`x = 0`, `y = spine_y`), positions
/// and cross-sections alike, fully from [`SCALE_FULL_Z`] down and fading to
/// none at [`SCALE_FROM_Z`]. The spine, the canal and the vertebral arteries
/// keep their size, and so does everything above the fade.
#[derive(Clone, Copy)]
struct Girth<'a> {
    f: &'a Frame,
    k: f32,
}

impl<'a> Girth<'a> {
    fn new(f: &'a Frame, p: &PhantomParams) -> Self {
        Self {
            f,
            k: p.neck_radius_mm / NOMINAL_RADIUS_MM,
        }
    }

    /// The scale at height `z` (average head).
    fn k(&self, z: f32) -> f32 {
        let t = ((SCALE_FROM_Z - z) / (SCALE_FROM_Z - SCALE_FULL_Z)).clamp(0.0, 1.0);
        1.0 + (self.k - 1.0) * t
    }

    /// A point of the nominal neck.
    fn at(&self, x: f32, y: f32, z: f32) -> Vec3 {
        let (k, c) = (self.k(z), spine_y(z));
        self.f.at(x * k, c + (y - c) * k, z)
    }

    /// A radius across the neck at height `z`.
    fn r(&self, r: f32, z: f32) -> f32 {
        r * self.k(z)
    }

    /// Half sizes: x and y scaled, z kept.
    fn size(&self, v: Vec3, z: f32) -> Vec3 {
        let k = self.k(z);
        Vec3::new(v.x * k, v.y * k, v.z)
    }

    /// `(x, y, z, radius)` stations as a tube.
    fn tube(&self, points: &[[f32; 4]]) -> Sdf {
        let pts: Vec<(Vec3, f32)> = points
            .iter()
            .map(|&[x, y, z, r]| (self.at(x, y, z), self.r(r, z)))
            .collect();
        Sdf::tube(&pts)
    }

    /// A [`flat_tube`] station: centre, half width, half depth.
    fn station(&self, x: f32, y: f32, z: f32, hx: f32, hy: f32) -> (Vec3, f32, f32) {
        (self.at(x, y, z), self.r(hx, z), self.r(hy, z))
    }

    fn ellipsoid(&self, x: f32, y: f32, z: f32, radii: Vec3) -> Sdf {
        Sdf::ellipsoid(self.at(x, y, z), self.size(radii, z))
    }
}

/// Where a point of the nominal neck's soft tissue lies in a phantom with
/// these parameters (see [`Girth`]).
#[cfg(test)]
pub(super) fn soft_tissue_point(p: &PhantomParams, v: Vec3) -> Vec3 {
    let f = Frame {
        s: Vec3::from(p.head_scale),
    };
    Girth::new(&f, p).at(v.x, v.y, v.z)
}

pub(super) fn neck(f: &Frame, p: &PhantomParams) -> Neck {
    let g = Girth::new(f, p);
    let larynx = larynx(g);
    let mut rest = vec![
        hyoid(g),
        larynx.node,
        trachea(g),
        constrictors(g),
        esophagus(g),
        thyroid(g, p),
    ];
    rest.extend(glands(f, g, p));
    rest.extend(spine(f, p.fov_inferior_mm));
    rest.extend(muscles(f, g, p));
    rest.push(Node::new(
        "neck_fat",
        "Neck fat",
        Tissue::Fat,
        fat_region(f),
    ));
    Neck {
        airway: airway(g, &larynx.epiglottis),
        surface: surface(g),
        canal: canal(f),
        vessels: vessels(f, g, p),
        rest,
    }
}

/// The skin: an oval column whose centre follows the spine, a little wider
/// than deep, with the laryngeal prominence in front. At the hyoid and below
/// its radius is [`PhantomParams::neck_radius_mm`] (see [`Girth`]).
fn surface(g: Girth) -> Sdf {
    let r = NOMINAL_RADIUS_MM;
    let column = g
        .tube(&[
            [10.0, 22.0, -60.0, r * 0.97],
            [10.0, 17.0, -130.0, r],
            [10.0, 19.5, -196.0, r * 1.04],
            [10.0, 28.0, -260.0, r * 1.1],
            [10.0, 36.0, BOTTOM, r * 1.14],
        ])
        .mirror_x();
    let prominence = g.ellipsoid(0.0, -44.0, -134.0, Vec3::new(12.0, 8.0, 14.0));
    // The submental skin, from under the chin (on the jaw, not scaled) to
    // the front of the neck above the larynx (scaled): a slimmer neck must
    // not leave the chin hanging below a recess.
    let submental = Sdf::round_cone(
        g.f.at(10.0, -56.0, -119.0),
        g.at(10.0, -30.0, -136.0),
        8.0,
        g.r(9.0, -136.0),
    )
    .mirror_x();
    column
        .smooth_union(prominence, 8.0)
        .smooth_union(submental, 8.0)
}

// ── Spine ───────────────────────────────────────────────────────────────────

/// The canal with the cord, from the foramen magnum down. It flares at the
/// foramen magnum and cuts it through the occipital bone.
fn canal(f: &Frame) -> Node {
    let station = |z: f32, hx: f32, hy: f32, dy: f32| (f.at(0.0, canal_y(z) + dy, z), hx, hy);
    let canal = flat_tube(
        &[
            station(-50.0, 15.0, 16.0, 0.0),
            station(-66.0, 15.0, 16.0, 0.0),
            station(-79.0, 14.0, 12.0, 0.0),
            station(-95.0, 12.5, 9.0, 0.0),
            station(-112.0, 12.5, 7.5, 0.0),
            station(-130.0, 12.5, 7.5, 0.0),
            station(-150.0, 12.5, 7.5, 0.0),
            station(-170.0, 12.5, 7.5, 0.0),
            station(-190.0, 12.5, 7.5, 0.0),
            station(-215.0, 10.5, 7.5, 0.0),
            station(-240.0, 9.0, 7.5, 0.0),
            station(-270.0, 8.5, 7.5, 0.0),
            station(BOTTOM, 8.5, 7.5, 0.0),
        ],
        4.0,
    )
    // Above it the intracranial cavity holds the medulla.
    .intersect(plane(f.at(0.0, 0.0, -64.0), Vec3::Z));
    let cord = flat_tube(
        &[
            station(-56.0, 6.0, 5.5, -0.5),
            station(-66.0, 6.5, 5.0, -0.5),
            station(-79.0, 6.0, 4.5, -0.5),
            station(-100.0, 6.0, 4.0, -0.5),
            station(-125.0, 6.2, 4.0, -0.5),
            station(-150.0, 7.0, 4.5, -0.5),
            station(-170.0, 7.0, 4.5, -0.5),
            station(-190.0, 6.0, 4.0, -0.5),
            station(-215.0, 5.0, 4.0, -0.5),
            station(-240.0, 4.5, 3.8, -0.5),
            station(BOTTOM, 4.5, 3.8, -0.5),
        ],
        3.0,
    );
    Node::new("spinal_canal", "SpinalCanal", Tissue::Csf, canal)
        .tg263(C_CANAL)
        .child(Node::new("spinal_cord", "SpinalCord", Tissue::WhiteMatter, cord).tg263(C_CORD))
}

/// A vertebra below the axis: centre height, body half width, depth and
/// height, spinous process length.
struct Level {
    key: &'static str,
    core: &'static str,
    name: &'static str,
    z: f32,
    body: [f32; 3],
    spinous: f32,
    thoracic: bool,
}

const LEVELS: [Level; 8] = [
    Level {
        key: "c3",
        core: "c3_core",
        name: "Vertebra_C3",
        z: -122.5,
        body: [10.0, 8.0, 7.0],
        spinous: 15.0,
        thoracic: false,
    },
    Level {
        key: "c4",
        core: "c4_core",
        name: "Vertebra_C4",
        z: -141.0,
        body: [10.5, 8.0, 7.0],
        spinous: 16.0,
        thoracic: false,
    },
    Level {
        key: "c5",
        core: "c5_core",
        name: "Vertebra_C5",
        z: -159.5,
        body: [11.0, 8.0, 7.0],
        spinous: 17.0,
        thoracic: false,
    },
    Level {
        key: "c6",
        core: "c6_core",
        name: "Vertebra_C6",
        z: -178.0,
        body: [11.5, 8.5, 7.0],
        spinous: 20.0,
        thoracic: false,
    },
    Level {
        key: "c7",
        core: "c7_core",
        name: "Vertebra_C7",
        z: -196.5,
        body: [12.0, 9.0, 7.5],
        spinous: 25.0,
        thoracic: false,
    },
    Level {
        key: "t1",
        core: "t1_core",
        name: "Vertebra_T1",
        z: -216.5,
        body: [12.5, 10.0, 8.0],
        spinous: 28.0,
        thoracic: true,
    },
    Level {
        key: "t2",
        core: "t2_core",
        name: "Vertebra_T2",
        z: -237.5,
        body: [13.0, 11.0, 8.5],
        spinous: 30.0,
        thoracic: true,
    },
    Level {
        key: "t3",
        core: "t3_core",
        name: "Vertebra_T3",
        z: -259.0,
        body: [13.5, 11.5, 9.0],
        spinous: 30.0,
        thoracic: true,
    },
];

/// Cortex over the marrow of a vertebra, mm.
const VERTEBRAL_CORTEX_MM: f32 = 1.3;

/// Where the vertebral arteries run through the transverse foramina.
const VERTEBRAL_ARTERY_X: f32 = 25.0;

fn vertebra(key: &'static str, core: &'static str, name: &'static str, shape: Sdf) -> Node {
    Node::new(key, name, Tissue::CorticalBone, shape)
        .roi(C_VERTEBRA)
        .child(Node::inset(
            core,
            "Vertebral marrow",
            Tissue::CancellousBone,
            VERTEBRAL_CORTEX_MM,
        ))
}

/// The neural arch round the canal at height `z`: pedicles, laminae and
/// the articular pillars on either side.
fn arch(f: &Frame, z: f32, hz: f32, pillars: f32, pillar_h: f32) -> Sdf {
    let c = f.at(0.0, canal_y(z), z);
    let (cx, cy) = (12.5, 7.5);
    let ring =
        Sdf::ellipsoid(c, Vec3::new(cx + 4.0, cy + 5.0, hz)).subtract(elliptic_cylinder(c, cx, cy));
    let pillar = Sdf::ellipsoid(
        c + Vec3::new(cx + pillars, 1.0, 0.0),
        Vec3::new(5.5, 7.0, pillar_h),
    )
    .mirror_x();
    ring.union(pillar)
}

/// Atlas: a ring round the dens and the canal, lateral masses under the
/// occipital condyles, transverse processes with their foramina.
fn atlas(f: &Frame) -> Node {
    let z = -79.0;
    let c = f.at(0.0, 31.5, z);
    let (a, b) = (15.0, 20.0);
    let ring =
        Sdf::ellipsoid(c, Vec3::new(a + 5.0, b + 5.5, 5.0)).subtract(elliptic_cylinder(c, a, b));
    let masses = Sdf::ellipsoid(f.at(19.0, 22.0, z), Vec3::new(7.0, 9.5, 6.0)).mirror_x();
    let transverse = Sdf::capsule(f.at(22.0, 24.0, z), f.at(38.0, 26.0, z - 1.0), 5.0)
        .subtract(elliptic_cylinder(f.at(31.0, 24.0, z), 3.2, 3.2))
        .mirror_x();
    let tubercle = Sdf::sphere(f.at(0.0, 57.0, z - 1.0), 5.0);
    vertebra(
        "c1",
        "c1_core",
        "Vertebra_C1",
        Sdf::union_all([ring, masses, transverse, tubercle]),
    )
}

/// Axis: body with the dens, the facets under the atlas, a heavy bifid
/// spinous process.
fn axis(f: &Frame) -> Node {
    let z = -103.0;
    let y = spine_y(z);
    let body = Sdf::rounded_box(f.at(0.0, y, z), Vec3::new(10.0, 8.5, 8.0), 3.0);
    let dens = Sdf::capsule(f.at(0.0, 18.5, -96.0), f.at(0.0, 18.5, -76.5), 5.5);
    let facets = Sdf::ellipsoid(f.at(16.0, 21.0, -91.0), Vec3::new(7.0, 9.0, 5.0)).mirror_x();
    let back = canal_y(z) + 7.5 + 3.0;
    let spinous = Sdf::round_cone(
        f.at(0.0, back, z - 1.0),
        f.at(4.0, back + 20.0, z - 9.0),
        6.0,
        4.0,
    )
    .mirror_x();
    let transverse = Sdf::rounded_box(f.at(23.0, y + 3.0, z + 3.0), Vec3::new(6.0, 5.0, 4.0), 2.0)
        .subtract(elliptic_cylinder(
            f.at(VERTEBRAL_ARTERY_X, y + 3.0, z),
            3.0,
            3.0,
        ))
        .mirror_x();
    vertebra(
        "c2",
        "c2_core",
        "Vertebra_C2",
        Sdf::union_all([
            body,
            dens,
            facets,
            arch(f, z - 1.0, 6.5, 5.0, 6.0),
            spinous,
            transverse,
        ]),
    )
}

fn typical(f: &Frame, l: &Level) -> Node {
    let [bx, by, h] = l.body;
    let y = spine_y(l.z);
    let body = Sdf::rounded_box(f.at(0.0, y, l.z), Vec3::new(bx, by, h), 3.0);
    let back = canal_y(l.z) + 7.5 + 4.0;
    // Cervical spinous processes point back and a little down; thoracic
    // ones steeply down.
    let drop = if l.thoracic { 0.9 } else { 0.35 };
    let spinous = Sdf::round_cone(
        f.at(0.0, back, l.z),
        f.at(0.0, back + l.spinous, l.z - l.spinous * drop),
        4.0,
        3.0,
    );
    let transverse = if l.thoracic {
        Sdf::rounded_box(
            f.at(22.0, canal_y(l.z) + 4.0, l.z),
            Vec3::new(9.0, 5.0, 5.0),
            2.0,
        )
        .mirror_x()
    } else {
        let x0 = bx - 1.0;
        let x1 = 31.0;
        Sdf::rounded_box(
            f.at((x0 + x1) / 2.0, y + 5.0, l.z),
            Vec3::new((x1 - x0) / 2.0, 5.5, 3.5),
            2.0,
        )
        .subtract(elliptic_cylinder(
            f.at(VERTEBRAL_ARTERY_X, y + 4.0, l.z),
            3.2,
            3.2,
        ))
        .mirror_x()
    };
    let (pillars, pillar_h) = if l.thoracic { (3.0, h) } else { (5.0, h + 1.2) };
    vertebra(
        l.key,
        l.core,
        l.name,
        Sdf::union_all([
            body,
            arch(f, l.z, 5.5, pillars, pillar_h),
            spinous,
            transverse,
        ]),
    )
}

/// The vertebrae down to the lowest the field of view reaches (an ROI
/// nothing shows would be empty), then the discs between their bodies (the
/// vertebrae win where they overlap).
fn spine(f: &Frame, fov_inferior_mm: f32) -> Vec<Node> {
    let levels: Vec<&Level> = LEVELS
        .iter()
        .filter(|l| (l.z + l.body[2]) * f.s.z > fov_inferior_mm)
        .collect();
    let mut nodes = vec![atlas(f), axis(f)];
    nodes.extend(levels.iter().map(|l| typical(f, l)));
    // C2 body, then the typical levels, and one more below for the last
    // disc.
    let mut bodies = vec![(-103.0, [10.0, 8.5, 8.0])];
    bodies.extend(LEVELS.iter().take(levels.len() + 1).map(|l| (l.z, l.body)));
    let discs = bodies.windows(2).map(|w| {
        let ((za, a), (zb, b)) = (w[0], w[1]);
        let (top, bottom) = (za - a[2], zb + b[2]);
        let z = (top + bottom) / 2.0;
        Sdf::rounded_box(
            f.at(0.0, spine_y(z), z),
            Vec3::new(
                (a[0] + b[0]) / 2.0 - 0.5,
                (a[1] + b[1]) / 2.0 - 0.5,
                (top - bottom) / 2.0 + 1.0,
            ),
            2.5,
        )
    });
    nodes.push(Node::new(
        "discs",
        "Intervertebral discs",
        Tissue::Disc,
        Sdf::union_all(discs),
    ));
    nodes
}

// ── Airway, larynx, oesophagus ──────────────────────────────────────────────

/// Oropharynx below the nasopharynx, the valleculae in front of the
/// epiglottis, the piriform sinuses beside the larynx.
fn airway(g: Girth, epiglottis: &Sdf) -> Sdf {
    let oropharynx = flat_tube(
        &[
            g.station(0.0, -4.5, -80.0, 9.0, 6.0),
            g.station(0.0, -4.5, -95.0, 12.0, 6.0),
            g.station(0.0, -5.0, -108.0, 12.0, 5.5),
            g.station(0.0, -5.0, -118.0, 12.0, 4.0),
        ],
        4.0,
    );
    let valleculae = g
        .ellipsoid(6.0, -16.0, -117.0, Vec3::new(5.0, 3.0, 4.0))
        .mirror_x();
    let piriform = g
        .ellipsoid(12.0, -6.0, -136.0, Vec3::new(4.0, 4.0, 11.0))
        .mirror_x();
    Sdf::union_all([oropharynx, valleculae, piriform]).subtract(epiglottis.clone())
}

struct Larynx {
    node: Node,
    epiglottis: Sdf,
}

/// Thyroid and cricoid cartilages, epiglottis and arytenoids round the
/// laryngeal airway (vestibule, glottis, subglottis).
fn larynx(g: Girth) -> Larynx {
    let k = g.k(-139.5);
    // Thyroid cartilage: two laminae meeting in front at the prominence.
    let front = g.at(0.0, -41.0, -139.5);
    let back = g.at(19.0, -13.0, -139.5);
    let along = back - front;
    let lamina = Sdf::rounded_box(
        Vec3::ZERO,
        Vec3::new(1.2 * k, along.length() / 2.0, 12.5),
        1.0,
    )
    .transformed(Affine3A::from_rotation_translation(
        Quat::from_rotation_z(-along.x.atan2(along.y)),
        (front + back) / 2.0,
    ))
    .union(Sdf::capsule(
        g.at(19.0, -12.0, -150.0),
        g.at(19.5, -9.0, -122.0),
        g.r(2.0, -139.5),
    ))
    .mirror_x();
    let thyroid = lamina.union(Sdf::capsule(
        g.at(0.0, -41.0, -128.0),
        g.at(0.0, -40.0, -151.0),
        g.r(2.0, -139.5),
    ));
    // Cricoid: a signet ring, low in front, a tall lamina behind.
    let ring = g.at(0.0, -17.0, -163.0);
    let hole = elliptic_cylinder(
        Vec3::new(ring.x, ring.y, 0.0),
        g.r(8.5, -163.0),
        g.r(8.5, -163.0),
    );
    let cricoid = g
        .ellipsoid(0.0, -17.0, -163.0, Vec3::new(11.5, 11.5, 5.0))
        .union(Sdf::rounded_box(
            g.at(0.0, -5.5, -158.0),
            g.size(Vec3::new(9.0, 2.2, 9.5), -158.0),
            1.5,
        ))
        .subtract(hole);
    let arytenoids = g
        .ellipsoid(5.0, -6.0, -146.0, Vec3::new(3.0, 3.5, 5.0))
        .mirror_x();
    // Epiglottis: a leaf curving up behind the tongue base, concave
    // backwards.
    let epiglottis = g
        .ellipsoid(0.0, -10.0, -118.0, Vec3::new(11.0, 7.0, 15.0))
        .shell(1.1)
        .intersect(plane(g.at(0.0, -10.0, -118.0), Vec3::Y))
        .intersect(plane(g.f.at(0.0, 0.0, -106.0), Vec3::Z));
    let air = Sdf::union_all([
        g.ellipsoid(0.0, -20.0, -132.0, Vec3::new(6.5, 10.0, 10.0)),
        // The glottis, overlapping the vestibule above so the passage is
        // open at any girth.
        g.ellipsoid(0.0, -21.0, -145.0, Vec3::new(4.0, 10.0, 4.0)),
        g.tube(&[
            [0.0, -20.0, -147.0, 6.0],
            [0.0, -18.0, -160.0, 7.5],
            [0.0, -17.0, -170.0, 8.0],
        ]),
    ]);
    let inner = g.ellipsoid(0.0, -20.0, -140.0, Vec3::new(15.0, 15.0, 17.0));
    // The air included: the subglottis reaches below the inner outline,
    // down into the trachea.
    let outline = Sdf::union_all([
        inner,
        thyroid.clone(),
        cricoid.clone(),
        arytenoids.clone(),
        epiglottis.clone(),
        air.clone(),
    ]);
    let node = Node::new("larynx", "Larynx", Tissue::Muscle, outline)
        .tg263(C_LARYNX)
        .children([
            Node::new("larynx_air", "Laryngeal airway", Tissue::Air, air),
            Node::new(
                "laryngeal_cartilage",
                "Laryngeal cartilage",
                Tissue::Cartilage,
                Sdf::union_all([thyroid, cricoid, arytenoids, epiglottis.clone()]),
            ),
            Node::new(
                "paraglottic_fat",
                "Paraglottic fat",
                Tissue::Fat,
                g.ellipsoid(9.0, -22.0, -134.0, Vec3::new(4.0, 9.0, 8.0))
                    .mirror_x(),
            ),
        ]);
    Larynx { node, epiglottis }
}

fn hyoid(g: Girth) -> Node {
    let body = Sdf::rounded_box(
        g.at(0.0, -33.0, -126.0),
        g.size(Vec3::new(9.0, 3.0, 5.0), -126.0),
        2.0,
    );
    let horns = g
        .tube(&[
            [8.0, -31.0, -125.0, 2.8],
            [18.0, -16.0, -121.0, 2.2],
            [21.0, -8.0, -119.0, 1.8],
        ])
        .mirror_x();
    Node::new(
        "hyoid",
        "Bone_Hyoid",
        Tissue::CorticalBone,
        body.union(horns),
    )
    .tg263(C_HYOID)
}

fn trachea(g: Girth) -> Node {
    let wall = g.tube(&[
        [0.0, -17.0, -166.0, 9.0],
        [0.0, -16.0, -196.0, 9.0],
        [0.0, -12.0, -240.0, 9.5],
        [0.0, -6.0, BOTTOM, 9.5],
    ]);
    Node::new("trachea", "Trachea", Tissue::Cartilage, wall)
        .tg263(C_TRACHEA)
        .child(Node::inset(
            "tracheal_air",
            "Tracheal air",
            Tissue::Air,
            2.0,
        ))
}

/// The muscular sleeve of the pharynx, open in front (to the mouth and
/// the larynx), with the collapsed lumen inside it.
fn constrictors(g: Girth) -> Node {
    let sleeve = flat_tube(
        &[
            g.station(0.0, -4.0, -58.0, 14.0, 9.0),
            g.station(0.0, -3.0, -80.0, 15.0, 9.0),
            g.station(0.0, -3.0, -100.0, 16.0, 8.5),
            g.station(0.0, -4.0, -118.0, 17.0, 8.0),
            g.station(0.0, -5.0, -138.0, 19.0, 8.0),
            g.station(0.0, -3.0, -160.0, 13.0, 6.0),
        ],
        4.0,
    )
    // Open in front: at the larynx, where the scale is full.
    .intersect(plane(g.at(0.0, -10.0, -138.0), Vec3::NEG_Y));
    Node::new("constrictors", "Musc_Constrict", Tissue::Muscle, sleeve).tg263(C_CONSTRICTOR)
}

fn esophagus(g: Girth) -> Node {
    let shape = flat_tube(
        &[
            g.station(0.0, -1.0, -160.0, 7.0, 4.0),
            g.station(0.0, -1.0, -175.0, 8.0, 5.0),
            g.station(0.0, 2.0, -196.0, 9.0, 5.0),
            g.station(0.0, 7.0, -240.0, 9.0, 5.5),
            g.station(0.0, 14.0, BOTTOM, 9.0, 5.5),
        ],
        4.0,
    );
    Node::new("esophagus", "Esophagus", Tissue::Muscle, shape).tg263(C_ESOPHAGUS)
}

// ── Glands ──────────────────────────────────────────────────────────────────

fn thyroid(g: Girth, p: &PhantomParams) -> Node {
    let s = p.thyroid_scale;
    let lobes = g
        .ellipsoid(10.0 + 7.0 * s, -16.0, -180.0, Vec3::new(7.0, 9.5, 20.0) * s)
        .mirror_x();
    let isthmus = Sdf::rounded_box(
        g.at(0.0, -28.0, -186.0),
        g.size(Vec3::new(12.0, 3.0 * s, 6.0 * s), -186.0),
        2.5,
    );
    Node::new(
        "thyroid",
        "Glnd_Thyroid",
        Tissue::Thyroid,
        lobes.smooth_union(isthmus, 3.0),
    )
    .tg263(C_THYROID)
}

/// Parotid (behind the ramus, over the back of the masseter, a deep lobe
/// towards the parapharyngeal space) and submandibular glands.
fn glands(f: &Frame, g: Girth, p: &PhantomParams) -> Vec<Node> {
    let s = p.parotid_scale;
    let parotid = |m: f32| {
        Sdf::ellipsoid(f.at(52.0 * m, 6.0, -72.0), Vec3::new(8.0, 16.0, 25.0) * s).smooth_union(
            Sdf::ellipsoid(f.at(40.0 * m, 12.0, -74.0), Vec3::new(7.0, 9.0, 14.0) * s),
            5.0,
        )
    };
    let submandibular = |m: f32| g.ellipsoid(30.0 * m, -26.0, -125.0, Vec3::new(9.0, 14.0, 9.0));
    vec![
        Node::new("parotid_l", "Parotid_L", Tissue::FattyGland, parotid(1.0)).tg263(C_PAROTID),
        Node::new("parotid_r", "Parotid_R", Tissue::FattyGland, parotid(-1.0)).tg263(C_PAROTID),
        Node::new(
            "submandibular_l",
            "Glnd_Submand_L",
            Tissue::SoftTissue,
            submandibular(1.0),
        )
        .tg263(C_SUBMANDIBULAR),
        Node::new(
            "submandibular_r",
            "Glnd_Submand_R",
            Tissue::SoftTissue,
            submandibular(-1.0),
        )
        .tg263(C_SUBMANDIBULAR),
    ]
}

// ── Vessels ─────────────────────────────────────────────────────────────────

/// Carotids (common, internal up into the carotid canal, external up into
/// the parotid), internal jugular veins up to the jugular foramina,
/// vertebral arteries through the transverse foramina and round the atlas
/// into the foramen magnum.
fn vessels(f: &Frame, g: Girth, p: &PhantomParams) -> Vec<Node> {
    let carotid: [&[[f32; 4]]; 3] = [
        &[
            [27.0, -10.0, BOTTOM, 4.0],
            [27.0, -9.0, -220.0, 4.0],
            [27.0, -8.0, -180.0, 4.0],
            [26.0, -4.0, -140.0, 4.3],
            [26.0, -3.0, -134.0, 3.6],
        ],
        &[
            [26.0, -3.0, -134.0, 3.0],
            [27.0, 0.0, -118.0, 2.8],
            [25.0, 5.0, -95.0, 2.7],
            [23.0, 10.0, -72.0, 2.6],
            [21.0, 10.0, -58.0, 2.6],
            [17.0, 2.0, -46.0, 2.5],
            [14.0, -6.0, -36.0, 2.4],
        ],
        &[
            [26.0, -3.0, -134.0, 2.8],
            [29.0, -6.0, -118.0, 2.6],
            [33.0, -2.0, -102.0, 2.5],
            [38.0, 6.0, -86.0, 2.4],
            [43.0, 10.0, -68.0, 2.2],
            [46.0, 12.0, -52.0, 2.0],
        ],
    ];
    let jugular: &[[f32; 4]] = &[
        [39.0, -4.0, BOTTOM, 7.0],
        [39.0, -4.0, -200.0, 7.0],
        [37.0, 0.0, -150.0, 6.8],
        [35.0, 6.0, -120.0, 6.5],
        [33.0, 10.0, -95.0, 6.0],
        [31.0, 13.0, -78.0, 5.5],
        [30.0, 20.0, -62.0, 5.0],
        [29.0, 26.0, -52.0, 4.5],
    ];
    let mut vertebral: Vec<[f32; 4]> = vec![[30.0, 0.0, BOTTOM, 2.2], [28.0, 6.0, -240.0, 2.2]];
    // In front of the C7 transverse process, then through C6 … C2.
    vertebral.push([VERTEBRAL_ARTERY_X, spine_y(-196.0) - 4.0, -196.0, 2.2]);
    for z in [-178.0, -159.5, -141.0, -122.5, -100.0] {
        vertebral.push([VERTEBRAL_ARTERY_X, spine_y(z) + 4.0, z, 2.2]);
    }
    vertebral.extend([
        [31.0, 24.0, -79.0, 2.2],
        [28.0, 42.0, -74.0, 2.0],
        [18.0, 47.0, -73.0, 2.0],
        [10.0, 38.0, -66.0, 2.0],
        [6.0, 30.0, -58.0, 2.0],
    ]);
    let carotid_side = |left: bool| {
        Sdf::union_all(carotid.map(|pts| {
            if left {
                g.tube(pts)
            } else {
                g.tube(&mirrored(pts))
            }
        }))
    };
    // The right internal jugular vein is usually the larger one.
    let ratio = p.jugular_ratio;
    let right_jugular: Vec<[f32; 4]> = mirrored(jugular)
        .into_iter()
        .map(|[x, y, z, r]| [x, y, z, r * ratio])
        .collect();
    vec![
        Node::new(
            "carotid_l",
            "A_Carotid_L",
            Tissue::Blood,
            carotid_side(true),
        )
        .tg263(C_CAROTID),
        Node::new(
            "carotid_r",
            "A_Carotid_R",
            Tissue::Blood,
            carotid_side(false),
        )
        .tg263(C_CAROTID),
        Node::new("jugular_l", "V_Jugular_L", Tissue::Blood, g.tube(jugular)).roi(C_JUGULAR),
        Node::new(
            "jugular_r",
            "V_Jugular_R",
            Tissue::Blood,
            g.tube(&right_jugular),
        )
        .roi(C_JUGULAR),
        Node::new(
            "vertebral_a_l",
            "A_Vertebral_L",
            Tissue::Blood,
            tube(f, &vertebral),
        )
        .roi(C_VERTEBRAL),
        Node::new(
            "vertebral_a_r",
            "A_Vertebral_R",
            Tissue::Blood,
            tube(f, &mirrored(&vertebral)),
        )
        .roi(C_VERTEBRAL),
    ]
}

// ── Muscles and fat ─────────────────────────────────────────────────────────

/// A layer of the soft tissue: from `from` to `to` mm below its surface,
/// cut to `region`. It reuses the soft tissue's value, so the skin is not
/// evaluated again.
struct Layer {
    from: f32,
    to: f32,
    region: Sdf,
    region_l: f32,
}

impl Layer {
    fn new(from: f32, to: f32, region: Sdf) -> Arc<Self> {
        let region_l = region.lipschitz();
        Arc::new(Self {
            from,
            to,
            region,
            region_l,
        })
    }
}

impl Field for Layer {
    fn value(&self, p: Vec3, parent: f32, parent_l: f32) -> (f32, f32) {
        let r = self.region.eval(p);
        let depth = -parent;
        let band = (self.from - depth).max(depth - self.to);
        (band.max(r), parent_l.max(self.region_l))
    }

    fn depth_needed(&self) -> f32 {
        if self.to.is_finite() {
            self.to
        } else {
            self.from
        }
    }

    fn outside(&self, p: Vec3) -> bool {
        self.region.eval(p) > 0.0
    }
}

/// A vertical round column through `(x, y)` (a cheap stand-in for an
/// infinite cylinder: a long tube), following the neck's [`Girth`].
fn column(g: Girth, x: f32, y: f32, r: f32) -> Sdf {
    g.tube(&[
        [x, y, 0.0, r],
        [x, y, SCALE_FROM_Z, r],
        [x, y, SCALE_FULL_Z, r],
        [x, y, BOTTOM - 100.0, r],
    ])
}

fn muscles(f: &Frame, g: Girth, p: &PhantomParams) -> Vec<Node> {
    let w = p.mandible_width_mm;
    let both = |pts: &[[f32; 4]]| g.tube(pts).mirror_x();
    // Planes and columns that run the neck's whole length are placed where
    // the scale is full.
    let full = SCALE_FULL_Z;
    let below_skull = plane(f.at(0.0, 0.0, -58.0), Vec3::Z);
    // Sternocleidomastoid: a flat band along the side of the neck, two
    // bundles side by side.
    let scm_path: [[f32; 4]; 6] = [
        [52.0, 33.0, -56.0, 7.0],
        [48.0, 16.0, -95.0, 7.5],
        [46.0, -8.0, -135.0, 7.0],
        [39.0, -17.0, -175.0, 6.5],
        [34.0, -22.0, -230.0, 6.0],
        [30.0, -20.0, BOTTOM, 6.0],
    ];
    let shifted = |d: f32| scm_path.map(|[x, y, z, r]| [x + 6.0 * d, y + 8.0 * d, z, r]);
    let scm = both(&shifted(-1.0)).smooth_union(both(&shifted(1.0)), 6.0);
    // The back of the neck, by depth under the soft tissue's surface:
    // trapezius, then the extensors (splenius and semispinalis capitis
    // over semispinalis cervicis and multifidus) with a fat plane between
    // the groups, wrapped round the back of the spine.
    let trapezius = Layer::new(
        0.5,
        6.5,
        plane(g.at(0.0, 40.0, full), Vec3::NEG_Y).intersect(below_skull.clone()),
    );
    let deep = column(g, 12.0, 46.0, 13.0).mirror_x();
    let superficial = Layer::new(
        7.5,
        f32::INFINITY,
        column(g, 0.0, 72.0, 52.0)
            .intersect(below_skull.clone())
            .subtract(deep.clone().offset(1.5)),
    );
    let deep = Layer::new(7.5, f32::INFINITY, deep.intersect(below_skull.clone()));
    let levator = both(&[
        [33.0, 30.0, -80.0, 7.0],
        [40.0, 35.0, -130.0, 11.0],
        [46.0, 40.0, -190.0, 12.0],
        [50.0, 44.0, -250.0, 12.0],
        [52.0, 46.0, BOTTOM, 12.0],
    ]);
    // Anterior and middle scalenes.
    let scalenes = both(&[
        [30.0, 16.0, -118.0, 5.0],
        [34.0, 14.0, -160.0, 7.0],
        [38.0, 10.0, -200.0, 8.0],
        [44.0, 6.0, -260.0, 9.0],
        [46.0, 6.0, BOTTOM, 9.0],
    ])
    .union(both(&[
        [33.0, 26.0, -105.0, 6.0],
        [38.0, 26.0, -150.0, 8.5],
        [44.0, 24.0, -200.0, 9.5],
        [50.0, 22.0, -260.0, 10.0],
        [52.0, 22.0, BOTTOM, 10.0],
    ]));
    let longus = both(&[
        [9.0, 9.0, -64.0, 4.5],
        [8.0, 7.0, -103.0, 4.5],
        [8.0, 2.5, -141.0, 4.5],
        [8.0, 3.5, -178.0, 4.5],
        [8.0, 9.0, -220.0, 4.5],
        [8.0, 14.0, BOTTOM, 4.5],
    ]);
    let masseter = Sdf::rounded_box(Vec3::ZERO, Vec3::new(5.0, 13.0, 27.0), 3.0)
        .transformed(Affine3A::from_rotation_translation(
            Quat::from_rotation_x(-0.14),
            Vec3::new(w + 7.5, -6.0 * f.s.y, -76.0 * f.s.z),
        ))
        .mirror_x();
    let pterygoids = Sdf::round_cone(
        f.at(22.0, -12.0, -62.0),
        Vec3::new(w - 5.0, 2.0 * f.s.y, -102.0 * f.s.z),
        7.0,
        8.0,
    )
    .union(Sdf::round_cone(
        f.at(24.0, -10.0, -54.0),
        Vec3::new(w, 8.0 * f.s.y, -52.0 * f.s.z),
        7.0,
        6.0,
    ))
    .mirror_x();
    // Soft palate, sloping back and down from the hard palate.
    let palate = Sdf::rounded_box(Vec3::ZERO, Vec3::new(14.0, 4.5, 11.0), 4.0).transformed(
        Affine3A::from_rotation_translation(Quat::from_rotation_x(-0.8), f.at(0.0, -20.0, -75.0)),
    );
    // Floor of the mouth (mylohyoid, geniohyoid) and the tongue base above
    // the hyoid; the anterior bellies of the digastrics under them.
    let floor = g
        .ellipsoid(0.0, -40.0, -108.0, Vec3::new(24.0, 30.0, 11.0))
        .union(g.ellipsoid(0.0, -22.0, -104.0, Vec3::new(18.0, 14.0, 13.0)))
        .union(both(&[
            [8.0, -66.0, -128.0, 4.5],
            [14.0, -38.0, -124.0, 4.5],
        ]));
    // Infrahyoid (strap) muscles in front of the larynx and the thyroid.
    let straps = flat_tube(
        &[
            g.station(9.0, -37.0, -124.0, 7.0, 3.0),
            g.station(12.0, -31.0, -145.0, 8.0, 3.0),
            g.station(12.0, -33.0, -165.0, 8.0, 3.0),
            g.station(13.0, -34.0, -190.0, 8.0, 3.0),
            g.station(14.0, -32.0, -240.0, 8.0, 3.5),
            g.station(14.0, -30.0, BOTTOM, 8.0, 3.5),
        ],
        3.0,
    )
    .mirror_x();
    let nuchal = Sdf::rounded_box(
        f.at(0.0, 80.0, (-58.0 + BOTTOM) / 2.0),
        f.at(1.2, 40.0, (-58.0 - BOTTOM) / 2.0),
        0.5,
    );
    vec![
        Node::new("soft_palate", "Soft palate", Tissue::Muscle, palate),
        Node::new("masseter", "Masseter muscles", Tissue::Muscle, masseter),
        Node::new(
            "pterygoids",
            "Pterygoid muscles",
            Tissue::Muscle,
            pterygoids,
        ),
        Node::new(
            "mouth_floor",
            "Floor of mouth muscles",
            Tissue::Muscle,
            floor,
        ),
        Node::new(
            "sternocleidomastoid",
            "Sternocleidomastoid muscles",
            Tissue::Muscle,
            scm,
        ),
        Node::new("straps", "Infrahyoid muscles", Tissue::Muscle, straps),
        Node::field("trapezius", "Trapezius", Tissue::Muscle, trapezius),
        Node::new(
            "nuchal_ligament",
            "Nuchal ligament",
            Tissue::Fibrous,
            nuchal,
        ),
        Node::field(
            "neck_extensors",
            "Splenius and semispinalis capitis",
            Tissue::Muscle,
            superficial,
        ),
        Node::field(
            "deep_extensors",
            "Semispinalis cervicis and multifidus",
            Tissue::Muscle,
            deep,
        ),
        Node::new(
            "levator_scapulae",
            "Levator scapulae",
            Tissue::Muscle,
            levator,
        ),
        Node::new("scalenes", "Scalene muscles", Tissue::Muscle, scalenes),
        Node::new("longus", "Prevertebral muscles", Tissue::Muscle, longus),
    ]
}

/// Below the skull base and behind the lips, whatever no structure claims
/// is fat: the fat planes between the neck muscles, the parapharyngeal and
/// buccal fat.
fn fat_region(f: &Frame) -> Sdf {
    let top = -58.0;
    let front = -60.0;
    Sdf::rounded_box(
        f.at(0.0, (front + 140.0) / 2.0, (top + BOTTOM) / 2.0),
        f.at(130.0, (140.0 - front) / 2.0, (top - BOTTOM) / 2.0),
        1.0,
    )
}
