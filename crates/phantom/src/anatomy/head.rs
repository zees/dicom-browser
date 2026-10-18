//! The head envelope (plan-58 P4): skin, fat and soft tissue over a skull
//! with a coarse base, the face skeleton with its sinuses and airways,
//! orbits and eyes, mandible and teeth, nose, mouth and ears. The brain
//! ([`super::brain`], [`super::fossa`]) and the neck ([`super::neck`]) hang
//! into it.
//!
//! Every position is written for the average adult and scaled by
//! [`PhantomParams::head_scale`]. Paired structures are built on the left
//! (`+x`) and mirrored. Coordinates: patient LPS mm, origin at the AC–PC
//! midpoint.

use glam::{Affine3A, Mat3, Quat, Vec3};

use super::PhantomParams;
use super::metastases::Lesion;
use crate::noise::NoiseSpec;
use crate::sdf::Sdf;
use crate::tissue::Tissue;
use crate::tree::Node;

// ── Colours (sRGB) ──────────────────────────────────────────────────────────

const C_EXTERNAL: [u8; 3] = [0, 200, 0];
const C_BONE: [u8; 3] = [230, 220, 170];
const C_MANDIBLE: [u8; 3] = [200, 180, 120];
const C_TEETH: [u8; 3] = [255, 255, 230];
const C_EYE: [u8; 3] = [255, 128, 0];
const C_LENS: [u8; 3] = [0, 220, 220];
const C_OPTIC_NERVE: [u8; 3] = [255, 230, 0];
const C_LACRIMAL: [u8; 3] = [170, 110, 255];
const C_ORAL_CAVITY: [u8; 3] = [255, 90, 60];
const C_COCHLEA: [u8; 3] = [0, 255, 160];

/// Positions and sizes of the average head, scaled per axis.
pub(super) struct Frame {
    pub(super) s: Vec3,
}

impl Frame {
    /// A point of the average head.
    pub(super) fn at(&self, x: f32, y: f32, z: f32) -> Vec3 {
        Vec3::new(x, y, z) * self.s
    }
}

/// Inside where `(p − point) · normal < 0`: `normal` points out of the
/// solid side.
pub(super) fn plane(point: Vec3, normal: Vec3) -> Sdf {
    let n = normal.normalize();
    Sdf::half_space(n, n.dot(point))
}

/// The inside of an elliptic cylinder along `z` (an ellipsoid far longer
/// than anything it is cut to).
pub(super) fn elliptic_cylinder(center: Vec3, rx: f32, ry: f32) -> Sdf {
    Sdf::ellipsoid(center, Vec3::new(rx, ry, 2000.0))
}

/// A band of width `2 · half` around the ellipse `(a, b)` centred at `c`
/// in the axial plane, unbounded in `z` (cut it).
fn elliptic_ring(c: Vec3, a: f32, b: f32, outer: f32, inner: f32) -> Sdf {
    elliptic_cylinder(c, a + outer, b + outer).subtract(elliptic_cylinder(c, a - inner, b - inner))
}

pub(super) fn head(p: &PhantomParams, lesions: &[Lesion]) -> Node {
    let f = Frame {
        s: Vec3::from(p.head_scale),
    };
    let eye_c = Vec3::new(p.interocular_mm / 2.0, -60.0 * f.s.y, -30.0 * f.s.z);
    let r_eye = p.globe_diameter_mm / 2.0;
    let orbit_apex = f.at(13.0, -28.0, -30.0);
    let orbit_front = eye_c + Vec3::new(2.0, -1.0, -1.0);

    let cavity = cavity(&f);
    let face = face_skeleton(&f, p, orbit_apex, orbit_front, eye_c);
    let base = skull_base(&f);
    let t = p.skull_thickness_mm;
    let table = t * (1.0 - p.diploe_fraction) / 2.0;
    let skull = Sdf::union_all([cavity.clone().offset(t), base, face.bones.clone()]);
    let diploe = cavity
        .clone()
        .offset(t - table)
        .subtract(cavity.clone().offset(table));
    let orbit = Sdf::round_cone(orbit_apex, orbit_front, 4.0, 16.0)
        .smooth_intersect(plane(eye_c - Vec3::Y * 10.0, Vec3::NEG_Y), 3.0);
    let nasal = nasal_airway(&f, p);

    // Sinuses: air inside the face bones, always behind a bony wall towards
    // the brain, the orbits and the nasal cavity.
    let wall = 1.5;
    let sinuses = sinus_shapes(&f, p)
        .intersect(skull.clone().offset(-wall))
        .subtract(cavity.clone().offset(wall))
        .subtract(orbit.clone().mirror_x().offset(wall))
        .subtract(nasal.clone().offset(wall))
        .subtract(ear_canals(&f).offset(wall));

    let brain = super::brain::brain(&f, p, lesions);

    let mandible = mandible(&f, p);
    let teeth = teeth(&f, p.missing_teeth);
    let ear = ear(&f, p);
    let nose = nose(&f, p);
    let neck = super::neck::neck(&f, p);
    let body = envelope(
        &f,
        p,
        &cavity,
        &face.bones,
        &mandible,
        &nose,
        &ear,
        &neck.surface,
        eye_c,
        r_eye,
    );

    let skin = 1.8;
    let fat = (p.scalp_thickness_mm - skin) * 0.55;

    let side = |left: bool| -> (Node, Node) {
        let m = |v: Vec3| {
            if left {
                v
            } else {
                v * Vec3::new(-1.0, 1.0, 1.0)
            }
        };
        let k = |l: &'static str, r: &'static str| if left { l } else { r };
        let c = m(eye_c);
        let apex = m(orbit_apex);
        let lens_c = c + Vec3::new(0.0, -(r_eye - 3.6), 0.0);
        let globe = Sdf::sphere(c, r_eye).smooth_union(
            Sdf::sphere(c + Vec3::new(0.0, -(r_eye + 1.4 - 7.8), 0.0), 7.8),
            1.0,
        );
        // Optic nerve: from the back of the globe, a little to the nasal
        // side, sagging slightly through the orbit, through the optic canal
        // to just short of the chiasm.
        let nasal_side = if left { -1.0 } else { 1.0 };
        let nerve = Sdf::tube(&[
            (c + Vec3::new(3.0 * nasal_side, r_eye - 1.0, 0.0), 2.4),
            ((c + apex) / 2.0 + Vec3::new(0.0, 0.0, -1.5), 2.3),
            (apex + Vec3::new(0.0, 1.0, 1.0), 2.1),
            (m(f.at(6.0, -12.0, -20.0)), 2.0),
        ])
        .subtract(globe.clone());
        let nerve = Node::new(
            k("optic_nerve_l", "optic_nerve_r"),
            k("OpticNrv_L", "OpticNrv_R"),
            Tissue::WhiteMatter,
            nerve,
        )
        .tg263(C_OPTIC_NERVE);

        // Recti: from the annulus at the apex to just in front of the
        // globe's equator.
        let lateral = if left { Vec3::X } else { Vec3::NEG_X };
        let recti = Sdf::union_all([Vec3::Z, Vec3::NEG_Z, lateral, -lateral].map(|d| {
            Sdf::round_cone(
                apex + d * 2.5,
                c + d * (r_eye + 1.0) + Vec3::new(0.0, -3.0, 0.0),
                1.5,
                2.6,
            )
        }));
        let orbit_side = if left {
            orbit.clone()
        } else {
            orbit
                .clone()
                .mirror_x()
                .intersect(plane(Vec3::ZERO, Vec3::X))
        };
        let orbit = Node::new(
            k("orbit_l", "orbit_r"),
            "Orbital fat",
            Tissue::Fat,
            orbit_side,
        )
        .children([
            Node::new(
                k("eye_l", "eye_r"),
                k("Eye_L", "Eye_R"),
                Tissue::Fibrous,
                globe,
            )
            .tg263(C_EYE)
            .child(
                Node::new(
                    k("vitreous_l", "vitreous_r"),
                    "Vitreous",
                    Tissue::Vitreous,
                    Sdf::sphere(c, r_eye - 1.0),
                )
                .child(
                    Node::new(
                        k("lens_l", "lens_r"),
                        k("Lens_L", "Lens_R"),
                        Tissue::Lens,
                        Sdf::ellipsoid(lens_c, Vec3::new(4.5, 2.0, 4.5)),
                    )
                    .tg263(C_LENS),
                ),
            ),
            Node::new(
                k("recti_l", "recti_r"),
                "Extraocular muscles",
                Tissue::Muscle,
                recti,
            ),
            Node::new(
                k("lacrimal_l", "lacrimal_r"),
                k("Glnd_Lacrimal_L", "Glnd_Lacrimal_R"),
                Tissue::SoftTissue,
                Sdf::ellipsoid(
                    c + Vec3::new(-12.0 * nasal_side, -4.0, 11.0),
                    Vec3::new(7.0, 8.0, 3.5),
                ),
            )
            .tg263(C_LACRIMAL),
        ]);
        (nerve, orbit)
    };
    let (nerve_l, orbit_l) = side(true);
    let (nerve_r, orbit_r) = side(false);

    let skull = Node::new("skull", "Skull", Tissue::CorticalBone, skull)
        .roi(C_BONE)
        .children([
            Node::new(
                "sinuses",
                "Sinuses, mastoid air cells, middle ears",
                Tissue::Air,
                sinuses,
            ),
            // The cochleae, fluid in the dense otic capsule.
            Node::new(
                "cochlea_l",
                "Cochlea_L",
                Tissue::Csf,
                Sdf::ellipsoid(f.at(33.0, 15.0, -40.0), Vec3::new(4.5, 4.0, 3.0)),
            )
            .tg263(C_COCHLEA),
            Node::new(
                "cochlea_r",
                "Cochlea_R",
                Tissue::Csf,
                Sdf::ellipsoid(f.at(-33.0, 15.0, -40.0), Vec3::new(4.5, 4.0, 3.0)),
            )
            .tg263(C_COCHLEA),
            Node::new("diploe", "Diploë", Tissue::CancellousBone, diploe),
            Node::new(
                "face_bone_core",
                "Facial bone marrow",
                Tissue::CancellousBone,
                face.solid.offset(-1.6),
            ),
        ]);
    let mandible = Node::new("mandible", "Bone_Mandible", Tissue::CorticalBone, mandible)
        .tg263(C_MANDIBLE)
        .child(Node::inset(
            "mandible_core",
            "Mandible marrow",
            Tissue::CancellousBone,
            2.2,
        ));
    let teeth = Node::new("teeth", "Teeth", Tissue::CorticalBone, teeth.whole)
        .roi(C_TEETH)
        .child(Node::new("enamel", "Enamel", Tissue::Enamel, teeth.crowns));

    // Oral cavity proper: tongue and floor of the mouth inside the dental
    // arches, with a film of air under the palate.
    let oral = Node::new(
        "oral_cavity",
        "Cavity_Oral",
        Tissue::Muscle,
        Sdf::ellipsoid(f.at(0.0, -44.0, -86.0), f.at(25.0, 32.0, 14.0)),
    )
    .tg263(C_ORAL_CAVITY)
    .child(Node::new(
        "oral_air",
        "Oral air",
        Tissue::Air,
        Sdf::ellipsoid(f.at(0.0, -50.0, -74.5), Vec3::new(14.0, 20.0, 1.6) * f.s),
    ));
    let cartilage = nose
        .clone()
        .offset(-2.6)
        .intersect(plane(f.at(0.0, -86.0, 0.0), Vec3::Y))
        .union(ear.offset(-1.4));

    Node::new("external", "External", Tissue::Skin, body)
        .tg263(C_EXTERNAL)
        .children([
            Node::new("nasal_cavity", "Nasal cavity", Tissue::Air, nasal),
            Node::new("pharynx", "Pharynx", Tissue::Air, neck.airway),
            Node::new(
                "ear_canals",
                "External auditory canals",
                Tissue::Air,
                ear_canals(&f),
            ),
            Node::inset("subcutaneous", "Subcutaneous fat", Tissue::Fat, skin).children([
                Node::new(
                    "cartilage",
                    "Nasal and auricular cartilage",
                    Tissue::Cartilage,
                    cartilage,
                ),
                // The orbits sit under the skin alone: the eyelids have
                // next to no fat, and the cornea must not be clipped.
                nerve_l,
                nerve_r,
                orbit_l,
                orbit_r,
                Node::inset("soft_tissue", "Soft tissue", Tissue::Muscle, fat).children(
                    [
                        neck.canal,
                        Node::new("intracranial", "Intracranial CSF", Tissue::Csf, cavity)
                            .children(
                                std::iter::once(super::brain::falx(&f, p))
                                    .chain(super::fossa::sellar(&f))
                                    .chain([brain]),
                            ),
                    ]
                    .into_iter()
                    .chain(neck.vessels)
                    .chain([teeth, skull, mandible, oral])
                    .chain(neck.rest),
                ),
            ]),
        ])
}

/// The intracranial cavity: the cerebral vault with the three cranial fossae
/// and a channel for the brainstem down to the foramen magnum.
pub(super) fn cavity(f: &Frame) -> Sdf {
    // Cerebral vault, floored over the orbits (anterior cranial fossa).
    let cerebrum = Sdf::ellipsoid(f.at(0.0, 12.0, 18.0), f.at(70.0, 86.0, 60.0))
        .smooth_intersect(plane(f.at(0.0, 0.0, -11.0), Vec3::NEG_Z), 10.0);
    // Olfactory groove between the orbital roofs.
    let olfactory = Sdf::ellipsoid(f.at(0.0, -38.0, -12.0), f.at(8.0, 26.0, 8.0));
    // Middle cranial fossae under the temporal lobes.
    let temporal = Sdf::ellipsoid(f.at(40.0, -4.0, -22.0), f.at(22.0, 26.0, 18.0)).mirror_x();
    // Sella turcica and the suprasellar cistern.
    let sella = Sdf::ellipsoid(f.at(0.0, -4.0, -16.0), f.at(16.0, 18.0, 10.0));
    let (posterior, brainstem) = posterior_fossa_parts(f);
    let k = 8.0;
    cerebrum
        .smooth_union(olfactory, k)
        .smooth_union(temporal, k)
        .smooth_union(sella, k)
        .smooth_union(super::fossa::pituitary_fossa(f), 2.0)
        .smooth_union(posterior, 2.0 * k)
        .smooth_union(brainstem, k)
        .smooth_subtract(petrous_ridges(f), 3.0)
}

#[cfg(test)]
pub(super) fn cavity_for_tests(f: &Frame) -> Sdf {
    cavity(f)
}

/// The external auditory canals.
fn ear_canals(f: &Frame) -> Sdf {
    Sdf::capsule(f.at(80.0, 20.0, -46.0), f.at(47.0, 21.0, -47.0), 3.4).mirror_x()
}

/// Posterior fossa (cerebellum) and the brainstem channel.
pub(super) fn posterior_fossa_parts(f: &Frame) -> (Sdf, Sdf) {
    (
        Sdf::ellipsoid(f.at(0.0, 48.0, -26.0), f.at(54.0, 40.0, 29.0)),
        Sdf::capsule(f.at(0.0, 22.0, -10.0), f.at(0.0, 34.0, -56.0), 14.0),
    )
}

/// The infratentorial space: everything below the tentorium (P6 models
/// its contents).
pub(super) fn posterior_fossa(f: &Frame) -> Sdf {
    let (posterior, brainstem) = posterior_fossa_parts(f);
    posterior.union(brainstem)
}

/// The petrous parts of the temporal bones: the ridges between the middle
/// and the posterior cranial fossae.
fn petrous_ridges(f: &Frame) -> Sdf {
    Sdf::round_cone(f.at(16.0, 6.0, -30.0), f.at(50.0, 24.0, -36.0), 4.0, 8.0).mirror_x()
}

/// The bone under and around the cranial base that the vault's offset does
/// not give: sphenoid body, clivus, petrous ridges, mastoids, the bony ear
/// canals, the occipital condyles.
fn skull_base(f: &Frame) -> Sdf {
    Sdf::union_all([
        Sdf::rounded_box(f.at(0.0, -12.0, -36.0), f.at(17.0, 16.0, 12.0), 4.0),
        Sdf::round_cone(f.at(0.0, 2.0, -30.0), f.at(0.0, 13.0, -62.0), 8.0, 7.0),
        petrous_ridges(f).offset(2.0),
        // The petrous pyramid holding the middle and inner ear.
        Sdf::round_cone(f.at(16.0, 6.0, -32.0), f.at(48.0, 24.0, -42.0), 6.0, 13.0).mirror_x(),
        Sdf::ellipsoid(f.at(52.0, 32.0, -52.0), f.at(10.0, 13.0, 14.0)).mirror_x(),
        Sdf::capsule(f.at(57.0, 20.0, -47.0), f.at(46.0, 21.0, -47.0), 5.5).mirror_x(),
        // Occipital condyles, on the atlas.
        Sdf::ellipsoid(f.at(17.0, 22.0, -68.0), Vec3::new(6.5, 10.0, 3.5)).mirror_x(),
    ])
}

struct FaceSkeleton {
    /// Every facial bone.
    bones: Sdf,
    /// The bones with a marrow core worth showing (zygoma, maxilla, palate).
    solid: Sdf,
}

fn face_skeleton(
    f: &Frame,
    p: &PhantomParams,
    orbit_apex: Vec3,
    orbit_front: Vec3,
    eye_c: Vec3,
) -> FaceSkeleton {
    let glabella = Sdf::ellipsoid(f.at(0.0, -70.0, -8.0), f.at(22.0, 9.0, 14.0));
    let brow = Sdf::tube(&[
        (f.at(-40.0, -62.0, -14.0), 5.0),
        (f.at(0.0, -72.0, -12.0), 6.0),
        (f.at(40.0, -62.0, -14.0), 5.0),
    ]);
    // A wall of bone around each orbit, open in front.
    // The rim recedes laterally.
    let orbit_wall = Sdf::round_cone(orbit_apex, orbit_front, 7.0, 19.0)
        .smooth_intersect(plane(eye_c - Vec3::Y * 8.0, Vec3::new(0.4, -1.0, 0.0)), 3.0)
        .smooth_intersect(
            plane(eye_c + Vec3::new(15.0, 2.0, 0.0), Vec3::new(0.8, 0.6, 0.0)),
            3.0,
        )
        .mirror_x();
    let zygoma = Sdf::ellipsoid(f.at(46.0, -52.0, -42.0), f.at(11.0, 13.0, 12.0))
        .union(Sdf::capsule(
            f.at(50.0, -42.0, -44.0),
            f.at(62.0, 4.0, -46.0),
            4.5,
        ))
        .mirror_x();
    let maxilla = Sdf::ellipsoid(f.at(25.0, -52.0, -60.0), f.at(18.0, 21.0, 18.0)).mirror_x();
    let palate = Sdf::rounded_box(f.at(0.0, -50.0, -67.0), f.at(24.0, 24.0, 3.5), 2.0);
    // Alveolar process around the upper tooth roots.
    let arch = UPPER_ARCH.scaled(f);
    let alveolar =
        elliptic_ring(arch.center(), arch.a, arch.b, 7.0, 7.0).intersect(Sdf::rounded_box(
            Vec3::new(0.0, arch.y0 - arch.b / 2.0, -73.0 * f.s.z),
            Vec3::new(arch.a + 8.0, arch.b / 2.0 + 10.0, 9.0 * f.s.z),
            3.0,
        ));
    let nasal_bones = Sdf::round_cone(
        f.at(0.0, -76.0, -18.0),
        f.at(0.0, -86.0, -36.0) + Vec3::new(0.0, -p.nose_projection_mm * 0.15, 0.0),
        5.0,
        3.5,
    );
    let ethmoid = Sdf::rounded_box(f.at(0.0, -50.0, -34.0), f.at(13.0, 22.0, 13.0), 4.0);
    let solid = Sdf::union_all([
        zygoma.clone(),
        maxilla.clone(),
        palate.clone(),
        alveolar.clone(),
    ]);
    FaceSkeleton {
        bones: Sdf::union_all([
            glabella,
            brow,
            orbit_wall,
            zygoma,
            maxilla,
            palate,
            alveolar,
            nasal_bones,
            ethmoid,
        ]),
        solid,
    }
}

/// Frontal, ethmoid, maxillary and sphenoid sinuses, before they are cut
/// to the bone around them.
fn sinus_shapes(f: &Frame, p: &PhantomParams) -> Sdf {
    // Mastoid air cells: a honeycomb, air between thin bony septa along the
    // zero set of a noise field.
    let mastoid = Sdf::ellipsoid(f.at(52.0, 32.0, -52.0), f.at(8.0, 11.0, 12.0))
        .subtract(Sdf::noise_sheet(
            NoiseSpec::fbm(p.texture_seed(0xA57), 1.0 / 7.0, 1),
            0.2,
        ))
        .mirror_x();
    // Middle ears, just medial of the ear canals' ends.
    let middle_ear = Sdf::ellipsoid(f.at(40.0, 20.0, -46.0), Vec3::new(3.0, 6.0, 7.0)).mirror_x();
    let mut parts = vec![
        mastoid,
        middle_ear,
        Sdf::ellipsoid(f.at(10.0, -50.0, -32.0), f.at(4.5, 17.0, 8.0)).mirror_x(),
        Sdf::ellipsoid(
            f.at(25.0, -52.0, -60.0),
            f.at(14.0, 19.0, 15.0) * p.maxillary_sinus_scale,
        )
        .mirror_x(),
        Sdf::ellipsoid(f.at(0.0, -12.0, -38.0), f.at(13.0, 12.0, 10.0)),
    ];
    if p.frontal_sinus_scale > 0.05 {
        let s = p.frontal_sinus_scale;
        parts.push(Sdf::ellipsoid(
            f.at(0.0, -72.0, -2.0 + 4.0 * (s - 1.0)),
            f.at(16.0 * s, 4.0, 11.0 * s),
        ));
    }
    Sdf::union_all(parts)
}

/// Nasal cavity with septum and turbinates, nostrils, choanae and the
/// nasopharynx down to the oropharynx.
fn nasal_airway(f: &Frame, p: &PhantomParams) -> Sdf {
    let tip = nose_tip(f, p);
    // Wide below, a narrow cleft above (olfactory region).
    let main = Sdf::rounded_box(f.at(0.0, -50.0, -52.0), f.at(12.0, 29.0, 12.0), 5.0).smooth_union(
        Sdf::rounded_box(f.at(0.0, -52.0, -34.0), f.at(6.0, 24.0, 9.0), 3.0),
        4.0,
    );
    let septum = Sdf::rounded_box(
        f.at(0.0, -48.0, -45.0),
        Vec3::new(1.0, 33.0, 24.0) * f.s,
        0.5,
    );
    let turbinates = Sdf::ellipsoid(f.at(11.0, -46.0, -55.0), f.at(4.5, 22.0, 5.0))
        .union(Sdf::ellipsoid(
            f.at(8.5, -48.0, -42.0),
            f.at(3.0, 18.0, 4.0),
        ))
        .mirror_x();
    let nostrils = Sdf::round_cone(
        f.at(6.0, -76.0, -56.0),
        Vec3::new(7.0, tip.y + 9.0, tip.z - 9.0),
        5.5,
        3.5,
    )
    .mirror_x();
    let pharynx =
        Sdf::round_cone(f.at(0.0, -24.0, -52.0), f.at(0.0, -10.0, -55.0), 9.0, 8.0).union(
            Sdf::round_cone(f.at(0.0, -10.0, -55.0), f.at(0.0, -4.0, -86.0), 8.0, 7.0),
        );
    main.subtract(septum)
        .subtract(turbinates)
        .union(nostrils)
        .union(pharynx)
}

/// The mandible: body (a band around the lower teeth, then straight back
/// to the angles, its lower border rising from the chin), rami with
/// condyles and coronoid processes.
fn mandible(f: &Frame, p: &PhantomParams) -> Sdf {
    let arch = LOWER_ARCH.scaled(f);
    let c = arch.center();
    let w = p.mandible_width_mm;
    let crest = -101.0 * f.s.z;
    let menton = f.at(0.0, -80.0, -138.0);
    let gonion = Vec3::new(w, 2.0 * f.s.y, -104.0 * f.s.z);

    let front = elliptic_ring(c, arch.a, arch.b, 8.0, 6.0)
        .intersect(plane(c + Vec3::Y * 4.0, Vec3::Y))
        .intersect(Sdf::rounded_box(
            Vec3::new(0.0, c.y - arch.b / 2.0, -120.0 * f.s.z),
            Vec3::new(arch.a + 10.0, arch.b / 2.0 + 10.0, 24.0 * f.s.z),
            1.0,
        ));
    // From the premolars straight back to the angle.
    let start = Vec3::new(arch.a + 1.0, c.y - 10.0, gonion.z);
    let along = (gonion - start).truncate();
    let back = Sdf::rounded_box(
        Vec3::ZERO,
        Vec3::new(6.0, along.length() / 2.0 + 4.0, 24.0 * f.s.z),
        3.0,
    )
    .transformed(Affine3A::from_rotation_translation(
        Quat::from_rotation_z(-along.x.atan2(along.y)),
        (start + gonion) / 2.0 + Vec3::new(0.0, 0.0, -6.0 * f.s.z),
    ))
    .mirror_x();
    let rise = (gonion - menton) * Vec3::new(0.0, 1.0, 1.0);
    let lower_border = plane(menton, Vec3::new(0.0, rise.z, -rise.y));
    let body = front
        .union(back)
        .smooth_intersect(lower_border, 4.0)
        .smooth_intersect(plane(Vec3::new(0.0, 0.0, crest), Vec3::Z), 2.0)
        .smooth_union(
            Sdf::ellipsoid(menton + f.at(0.0, 4.0, 10.0), f.at(14.0, 6.0, 8.0)),
            5.0,
        );

    // Ramus, tilted back, with the condyle on top and the coronoid process
    // in front.
    let ramus = Sdf::rounded_box(Vec3::ZERO, Vec3::new(3.5, 14.0, 27.0 * f.s.z), 3.0).transformed(
        Affine3A::from_rotation_translation(
            Quat::from_rotation_x(-0.14),
            Vec3::new(w + 1.0, 6.0 * f.s.y, -78.0 * f.s.z),
        ),
    );
    let condyle = Sdf::ellipsoid(
        Vec3::new(w + 2.0, 10.0 * f.s.y, -50.0 * f.s.z),
        Vec3::new(10.0, 5.5, 6.0),
    );
    let coronoid = Sdf::round_cone(
        Vec3::new(w - 1.0, -6.0 * f.s.y, -90.0 * f.s.z),
        Vec3::new(w - 2.0, -14.0 * f.s.y, -64.0 * f.s.z),
        5.0,
        2.5,
    );
    let ramus = ramus.union(condyle).smooth_union(coronoid, 3.0).mirror_x();
    body.smooth_union(ramus, 8.0)
}

/// A dental arch: the ellipse `x = a sin θ, y = y0 − b cos θ` through the
/// tooth centres, and the occlusal plane height.
#[derive(Clone, Copy)]
struct Arch {
    a: f32,
    b: f32,
    y0: f32,
    occlusal: f32,
}

const UPPER_ARCH: Arch = Arch {
    a: 30.0,
    b: 48.0,
    y0: -26.0,
    occlusal: -90.0,
};

const LOWER_ARCH: Arch = Arch {
    a: 28.0,
    b: 44.0,
    y0: -24.0,
    occlusal: -90.0,
};

impl Arch {
    fn scaled(&self, f: &Frame) -> Arch {
        Arch {
            a: self.a * f.s.x,
            b: self.b * f.s.y,
            y0: self.y0 * f.s.y,
            occlusal: self.occlusal * f.s.z,
        }
    }

    fn center(&self) -> Vec3 {
        Vec3::new(0.0, self.y0, self.occlusal)
    }

    fn point(&self, theta: f32) -> Vec3 {
        Vec3::new(
            self.a * theta.sin(),
            self.y0 - self.b * theta.cos(),
            self.occlusal,
        )
    }

    /// Outward (buccal / labial) unit normal at `theta`.
    fn outward(&self, theta: f32) -> Vec3 {
        Vec3::new(theta.sin() / self.a, -theta.cos() / self.b, 0.0).normalize()
    }

    /// The angle at arc length `s` from the midline.
    fn theta_at(&self, s: f32) -> f32 {
        let (mut theta, mut walked) = (0.0f32, 0.0f32);
        let step = 1e-3;
        while walked < s && theta < 2.5 {
            walked += (self.point(theta + step) - self.point(theta)).length();
            theta += step;
        }
        theta
    }
}

/// One tooth per quadrant, from the central incisor back: mesiodistal
/// width, buccolingual width, crown height, root length (mm), and the labial
/// tilt of its long axis (rad).
struct ToothSpec(f32, f32, f32, f32, f32);

const UPPER_TEETH: [ToothSpec; 8] = [
    ToothSpec(8.5, 7.0, 10.5, 12.0, 0.22),
    ToothSpec(6.5, 6.0, 9.0, 12.5, 0.20),
    ToothSpec(7.5, 8.0, 10.0, 16.0, 0.18),
    ToothSpec(7.0, 9.0, 8.5, 13.0, 0.10),
    ToothSpec(6.5, 9.0, 8.0, 13.0, 0.08),
    ToothSpec(10.0, 11.0, 7.5, 11.0, 0.04),
    ToothSpec(9.0, 11.0, 7.0, 10.5, 0.02),
    ToothSpec(8.5, 10.0, 6.5, 10.0, 0.0),
];

const LOWER_TEETH: [ToothSpec; 8] = [
    ToothSpec(5.0, 6.0, 9.0, 12.5, 0.25),
    ToothSpec(5.5, 6.0, 9.5, 14.0, 0.22),
    ToothSpec(7.0, 7.5, 11.0, 16.0, 0.15),
    ToothSpec(7.0, 7.5, 8.5, 14.0, 0.08),
    ToothSpec(7.0, 8.0, 8.0, 14.5, 0.05),
    ToothSpec(11.0, 10.5, 7.5, 13.0, 0.0),
    ToothSpec(10.5, 10.0, 7.0, 13.0, -0.05),
    ToothSpec(10.0, 9.5, 6.5, 11.0, -0.08),
];

/// The bit of tooth `k` (0 = central incisor … 7 = third molar) in
/// [`PhantomParams::missing_teeth`]: upper right 0–7, upper left 8–15,
/// lower left 16–23, lower right 24–31 (the order of the FDI quadrants).
pub fn tooth_bit(upper: bool, left: bool, k: usize) -> u32 {
    let quadrant = match (upper, left) {
        (true, false) => 0,
        (true, true) => 1,
        (false, true) => 2,
        (false, false) => 3,
    };
    1 << (quadrant * 8 + k)
}

struct Teeth {
    whole: Sdf,
    crowns: Sdf,
}

fn teeth(f: &Frame, missing: u32) -> Teeth {
    let mut whole = Vec::new();
    let mut crowns = Vec::new();
    for (upper, arch, specs) in [
        (true, UPPER_ARCH.scaled(f), &UPPER_TEETH),
        (false, LOWER_ARCH.scaled(f), &LOWER_TEETH),
    ] {
        // Upper roots go up, lower roots down.
        let root_dir = if upper { Vec3::Z } else { Vec3::NEG_Z };
        let mut s = 0.0;
        for (k, ToothSpec(w, bl, crown, root, tilt)) in specs.iter().enumerate() {
            let theta = arch.theta_at(s + w / 2.0);
            s += w + 0.3;
            for left in [true, false] {
                if missing & tooth_bit(upper, left, k) != 0 {
                    continue;
                }
                let mx = if left { 1.0 } else { -1.0 };
                let m = Vec3::new(mx, 1.0, 1.0);
                let pos = arch.point(theta) * m;
                // Local frame: x along the arch, y buccal, z towards the
                // root; tilted so the crown leans out.
                let y = arch.outward(theta) * m;
                let x = y.cross(root_dir);
                let basis = Mat3::from_cols(x, y, root_dir) * Mat3::from_rotation_x(*tilt);
                let place = Affine3A::from_mat3_translation(basis, pos);
                let crown_shape = Sdf::rounded_box(
                    Vec3::new(0.0, 0.0, crown / 2.0),
                    Vec3::new(w / 2.0 - 0.15, bl / 2.0, crown / 2.0),
                    (bl / 2.0).min(2.5),
                );
                let root_shape = Sdf::round_cone(
                    Vec3::new(0.0, 0.0, crown * 0.8),
                    Vec3::new(0.0, 0.0, crown + root - 1.0),
                    w.min(*bl) * 0.36,
                    1.0,
                );
                crowns.push(crown_shape.clone().transformed(place));
                whole.push(crown_shape.smooth_union(root_shape, 1.5).transformed(place));
            }
        }
    }
    Teeth {
        whole: Sdf::union_all(whole),
        crowns: Sdf::union_all(crowns),
    }
}

/// Where the nose tip is.
fn nose_tip(f: &Frame, p: &PhantomParams) -> Vec3 {
    NASION * f.s + Vec3::new(0.0, -p.nose_projection_mm, -p.nose_length_mm * 0.75 * f.s.z)
}

/// Skin over the nasion, average head.
const NASION: Vec3 = Vec3::new(0.0, -78.0, -18.0);

/// The external nose: a pyramid from the nasion to the tip, alae and
/// columella.
fn nose(f: &Frame, p: &PhantomParams) -> Sdf {
    let nasion = NASION * f.s;
    let tip = nose_tip(f, p);
    let subnasale = f.at(0.0, -84.0, -64.0);
    let axis = tip - nasion;
    let dorsum = Sdf::round_cone(nasion, tip, 4.0, 7.5);
    // The body widens towards the base and sits behind the dorsum.
    let body = Sdf::ellipsoid(Vec3::ZERO, Vec3::new(10.0, 9.0, axis.length() / 2.0)).transformed(
        Affine3A::from_rotation_translation(
            Quat::from_rotation_arc(Vec3::Z, axis.normalize()),
            nasion.lerp(tip, 0.6) + Vec3::new(0.0, 8.0, 0.0),
        ),
    );
    let alae = Sdf::ellipsoid(
        Vec3::new(12.0, tip.y + 11.0, tip.z - 4.0),
        Vec3::new(7.0, 8.5, 6.0),
    )
    .mirror_x();
    let columella = Sdf::capsule(tip, tip.lerp(subnasale, 0.8), 4.0);
    dorsum
        .smooth_union(body, 6.0)
        .smooth_union(alae, 5.0)
        .smooth_union(columella, 3.0)
}

/// The left auricle (mirror it for both): a cartilage plate with a thick
/// rim, a lobule and a hollow concha, standing off the head.
fn ear(f: &Frame, p: &PhantomParams) -> Sdf {
    let s = p.ear_length_mm / 62.0;
    let plate = Sdf::ellipsoid(Vec3::ZERO, Vec3::new(2.5, 16.0, 30.0) * s);
    let rim = Sdf::ellipsoid(Vec3::new(0.5, 0.5, 0.5) * s, Vec3::new(5.0, 17.0, 31.0) * s)
        .subtract(Sdf::ellipsoid(
            Vec3::new(0.0, -1.0, -1.0) * s,
            Vec3::new(9.0, 13.0, 26.0) * s,
        ));
    let lobule = Sdf::ellipsoid(
        Vec3::new(0.0, -1.0, -23.0) * s,
        Vec3::new(4.5, 8.0, 8.0) * s,
    );
    let concha = Sdf::sphere(Vec3::new(8.0, -3.0, -4.0) * s, 9.0 * s);
    let local = plate
        .union(rim)
        .smooth_union(lobule, 3.0)
        .smooth_subtract(concha, 2.0);
    let center = f.at(67.0, 22.0, -42.0);
    let place = Affine3A::from_rotation_translation(
        Quat::from_rotation_z(-p.ear_protrusion_deg.to_radians()) * Quat::from_rotation_x(0.2),
        center,
    );
    local.transformed(place).mirror_x()
}

/// The body surface: cranium, temples, the face skeleton under its soft
/// tissue, cheeks, eyelids, jaw, nose, lips, ears and neck, blended into one
/// skin.
#[allow(clippy::too_many_arguments)]
fn envelope(
    f: &Frame,
    p: &PhantomParams,
    cavity: &Sdf,
    face_bones: &Sdf,
    mandible: &Sdf,
    nose: &Sdf,
    ear: &Sdf,
    neck: &Sdf,
    eye_c: Vec3,
    r_eye: f32,
) -> Sdf {
    let over_bone = p.skull_thickness_mm + p.scalp_thickness_mm;
    // The scalp follows the whole cavity, base and posterior fossa
    // included: the bone is clipped to the skin, so any bone left uncovered
    // would be a hole in the skull.
    let cranium = cavity.clone().offset(over_bone);
    let temples = Sdf::ellipsoid(f.at(56.0, -6.0, -34.0), f.at(16.0, 34.0, 26.0)).mirror_x();
    let face = face_bones.clone().offset(0.6 * p.face_soft_tissue_mm);
    let cheeks = Sdf::ellipsoid(f.at(31.0, -60.0, -68.0), f.at(18.0, 14.0, 20.0)).mirror_x();
    // Closed lids: just over the cornea.
    let eyelids = Sdf::sphere(eye_c + Vec3::new(0.0, 0.0, 0.5), r_eye + 1.4 + 2.6).mirror_x();
    let jaw = mandible.clone().offset(p.face_soft_tissue_mm);
    // Tongue and floor of the mouth: fills the arch of the mandible, which
    // the offset above leaves hollow.
    let mouth_floor = Sdf::ellipsoid(f.at(0.0, -40.0, -100.0), f.at(32.0, 40.0, 26.0));
    let lips = Sdf::ellipsoid(f.at(0.0, -84.0, -85.0), f.at(25.0, 10.0, 9.0)).smooth_union(
        Sdf::ellipsoid(f.at(0.0, -82.0, -99.0), f.at(24.0, 10.0, 9.0)),
        3.0,
    );
    let mouth_line = Sdf::ellipsoid(f.at(0.0, -94.0, -92.0), Vec3::new(22.0, 9.0, 1.0) * f.s);
    cranium
        .smooth_union(temples, 12.0)
        .smooth_union(face, 10.0)
        .smooth_union(cheeks, 12.0)
        .smooth_union(eyelids, 4.0)
        .smooth_union(jaw, 10.0)
        .smooth_union(mouth_floor, 10.0)
        .smooth_union(nose.clone(), 5.0)
        .smooth_union(lips, 6.0)
        .smooth_union(neck.clone(), 14.0)
        .smooth_union(ear.clone(), 3.0)
        .smooth_subtract(mouth_line, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::SplitMix64;
    use crate::tree::StructureTree;

    /// Every point of the bony shell around the intracranial cavity belongs
    /// to the skull, or to something that passes through it (orbits, optic
    /// nerves, air passages): never to soft tissue or the air outside.
    fn skull_is_closed(seed: u64) {
        let p = PhantomParams::from_seed(seed);
        let tree = StructureTree::build(vec![head(&p, &[])]);
        let cavity = cavity(&Frame {
            s: Vec3::from(p.head_scale),
        });
        let mut rng = SplitMix64::new(seed ^ 0xC0FFEE);
        let mid = p.skull_thickness_mm / 2.0;
        let mut checked = 0;
        while checked < 4000 {
            let q = Vec3::new(
                rng.range_f32(-90.0, 90.0),
                rng.range_f32(-100.0, 120.0),
                rng.range_f32(-80.0, 100.0),
            );
            if (cavity.eval(q) - mid).abs() > 0.4 {
                continue;
            }
            checked += 1;
            let key = tree
                .info(tree.label_at(q))
                .map_or("outside", |i| i.key.as_str());
            assert!(
                !matches!(key, "outside" | "external" | "subcutaneous" | "soft_tissue"),
                "seed {seed}: the skull shell at {q} is {key}"
            );
        }
    }

    #[test]
    fn skull_is_closed_for_several_seeds() {
        for seed in 0..4 {
            skull_is_closed(seed);
        }
    }
}
