//! Room's-eye linac model — the badge drawn in the MLC pane (plan-26).
//!
//! The MLC pane's subject is the delivery: gantry angle, table angle, where the
//! source is relative to the body. The plan-25 mannequin cannot show any of it,
//! because it is drawn *from the source* — the machine is precisely what is
//! missing. This widget steps outside the patient frame: stand in the room,
//! watch the machine turn, and let the couch move when the plan says it moves.
//!
//! **The scene is built in the room frame.** Everything else in this viewer
//! works in patient LPS, where a table kick reads as the gantry's orbit plane
//! tilting around a patient who never moves. That is correct, and it is the
//! wrong frame here: it makes the gantry wander off its own axis and lands the
//! same gantry angle somewhere different on screen for every table angle. So
//! the rotation axis is fixed, the stand never moves, gantry 0 is always
//! straight up, and a table kick turns the couch. At table 0 the room frame and
//! patient LPS coincide; the two are the same rigid scene, related by
//! [`rot_vertical`] (asserted in the tests).
//!
//! **Invariant — the table angle is applied exactly once.** It goes into the
//! patient/couch transform ([`rot_vertical`] by `−t` about the isocenter) and
//! the machine is built from `beam_direction(g, 0)`. Feeding it to both
//! produces a scene rotated twice that looks almost right, which is the worst
//! kind of wrong. Same shape as the MPR viewer's "the `materialize_*` functions
//! do the origin shift exactly once".
//!
//! Lengths are in *figure units*: the mannequin is 2 units tall and stands for
//! a 1700 mm patient, so a 1000 mm SAD is 1.176 units. Nothing about that
//! distance is fudged. The only schematic quantities are the ones with no
//! clinical meaning — the arm's cross-section, the stand's size, and the
//! gantry face's axial offset.

use egui::{Color32, Painter, Pos2, Rect, Stroke};

use crate::model::{PatientPosition, RtPlan, RtPlanBeam};

use super::bev;
use super::body_region::BodyRegion;
use super::geometry::{add3, cross3, normalize3, scale3};
use super::orientation_figure::{self, BodyPart, FigureBody, ViewBasis};

// ---------------------------------------------------------------------------
// Camera and badge
// ---------------------------------------------------------------------------

/// Fixed room camera, relative to the isocenter. Chosen once, deliberately: see
/// plan-26. Changing it re-teaches every user's reading of the widget, so it is
/// not a knob.
///
/// It keeps the plan-25 handedness at table 0, maps the gantry to a clock
/// (G0 up, G90 right, G180 down) that holds at *every* table angle, and leaves
/// the gantry arm about 70 % of its true length on screen.
const ROOM_EYE: [f32; 3] = [0.85, -0.80, -1.15];
/// Room vertical = patient anterior at table 0.
const ROOM_UP: [f32; 3] = [0.0, -1.0, 0.0];

/// Largest side length of the room badge, in points. Much larger than the
/// mannequin's: the machine spans the whole box and the patient is only about a
/// third of it.
pub(super) const BADGE_SIZE: f32 = 160.0;
/// Smallest side length the badge shrinks to before it is dropped — below this
/// the machine no longer reads as one.
const MIN_BADGE_SIZE: f32 = 72.0;
/// The badge never takes more than this fraction of the pane's shorter side, so
/// it cannot cover more than a corner of the view. A pane in a split layout
/// gets a smaller badge rather than none.
const MAX_PANE_FRACTION: f32 = 0.5;

// ---------------------------------------------------------------------------
// Scale and geometry
// ---------------------------------------------------------------------------

/// Figure units per mm — the mannequin is 2 units tall and stands for a 1700 mm
/// patient.
const UNITS_PER_MM: f32 = 2.0 / 1700.0;
/// Source-axis distance for a beam that declares none.
const DEFAULT_SAD_MM: f32 = 1000.0;

/// Half-width of the couch slab, and of both gantry legs: the machine reads as
/// one structure spanning the patient rather than a rod parked beside a table.
const HALF_W: f32 = 0.265;
/// The gantry arm's cross-section: radial half-thickness of the long leg, axial
/// half-thickness of the short one. Schematic.
const ARM_HALF_T: f32 = 0.085;
/// Axial offset of the gantry face from the isocenter plane, on the far side
/// from the couch base so the two can never sweep through each other.
/// Schematic.
const FACE_Z: f32 = 1.15;

const HEAD_HALF_R: f32 = 0.15;
const HEAD_HALF_W: f32 = 0.20;
const HEAD_HALF_N: f32 = 0.17;
const SNOUT_HALF: f32 = 0.10;

const STAND_HALF_V: f32 = 0.86;
const STAND_HALF_H: f32 = 0.44;
const STAND_HALF_N: f32 = 0.13;

/// Couch slab: top surface just posterior of the mannequin's back.
const COUCH_TOP_Y: f32 = 0.135;
const COUCH_BOTTOM_Y: f32 = 0.195;
const COUCH_FOOT_Z: f32 = -1.06;
const COUCH_HEAD_Z: f32 = 1.00;
/// One long slab has a single mean depth and mis-sorts against the arm when the
/// gantry swings underneath, so the couch is split along its length.
const COUCH_SEGMENTS: usize = 8;

const PEDESTAL_HALF_X: f32 = 0.15;
const PEDESTAL_BOTTOM_Y: f32 = 0.80;

const ARM_COLOR: Color32 = Color32::from_rgb(150, 156, 166);
/// A shade off the arm's: the head is the one part of the machine that has to
/// be findable at a glance, and at an oblique gantry angle it otherwise merges
/// into the leg it hangs on.
const HEAD_COLOR: Color32 = Color32::from_rgb(128, 134, 146);
const STAND_COLOR: Color32 = Color32::from_rgb(74, 79, 88);
const SNOUT_COLOR: Color32 = Color32::from_rgb(112, 118, 128);
const COUCH_COLOR: Color32 = Color32::from_rgb(120, 130, 146);
const PEDESTAL_COLOR: Color32 = Color32::from_rgb(94, 102, 116);
// Premultiplied, because `Color32::from_rgba_unmultiplied` is not `const`:
// (255, 226, 120) at 25 % and (146, 198, 236) at 75 %.
const BEAM_COLOR: Color32 = Color32::from_rgba_premultiplied(64, 57, 30, 64);
const ARC_COLOR: Color32 = Color32::from_rgba_premultiplied(109, 148, 177, 190);
const ISO_COLOR: Color32 = Color32::from_rgb(255, 214, 96);

// ---------------------------------------------------------------------------
// Primitives
// ---------------------------------------------------------------------------

/// Oriented box as its 8 corners, from a centre and three **half-extent
/// vectors** (already scaled).
fn obox(c: [f32; 3], a: [f32; 3], b: [f32; 3], d: [f32; 3]) -> Vec<[f32; 3]> {
    let mut pts = Vec::with_capacity(8);
    for sa in [-1.0f32, 1.0] {
        for sb in [-1.0f32, 1.0] {
            for sd in [-1.0f32, 1.0] {
                pts.push(add3(
                    c,
                    add3(scale3(a, sa), add3(scale3(b, sb), scale3(d, sd))),
                ));
            }
        }
    }
    pts
}

/// Axis-aligned box from its min/max corner, in room coordinates.
fn aabb(min: [f32; 3], max: [f32; 3]) -> Vec<[f32; 3]> {
    let c = [
        0.5 * (min[0] + max[0]),
        0.5 * (min[1] + max[1]),
        0.5 * (min[2] + max[2]),
    ];
    obox(
        c,
        [0.5 * (max[0] - min[0]), 0.0, 0.0],
        [0.0, 0.5 * (max[1] - min[1]), 0.0],
        [0.0, 0.0, 0.5 * (max[2] - min[2])],
    )
}

/// Rotation by `deg` about the room vertical through the isocenter.
///
/// The sign convention is pinned by the frame identity this widget rests on:
/// `rot_vertical(beam_direction(g, 0), t) == beam_direction(g, t)`. The patient
/// and couch therefore take `−t`, which is what puts them back where the
/// patient-frame model has them.
fn rot_vertical(v: [f32; 3], deg: f32) -> [f32; 3] {
    let (sin, cos) = deg.to_radians().sin_cos();
    [v[0] * cos + v[2] * sin, v[1], -v[0] * sin + v[2] * cos]
}

/// Where the source sits: `iso − dir · SAD`.
fn head_center(dir: [f32; 3], sad: f32) -> [f32; 3] {
    scale3(dir, -sad)
}

// ---------------------------------------------------------------------------
// The machine
// ---------------------------------------------------------------------------

/// The rotating structure and the stand it turns in, for a beam travelling
/// along `dir` and orbiting about `axis`, with `up` the room vertical.
///
/// Parameterised by the frame rather than by an angle so the tests can build
/// the *patient-frame* machine (`dir = beam_direction(g, t)`, axis and up
/// turned by `t`) and check it against the rotated room-frame one. The caller
/// in this module always passes the room frame; see the module invariant.
fn machine_parts(dir: [f32; 3], axis: [f32; 3], up: [f32; 3], sad: f32) -> Vec<BodyPart> {
    // Radial (isocenter → source), tangential (the legs' width), axial.
    let r = normalize3(scale3(dir, -1.0));
    let n = normalize3(axis);
    let w = normalize3(cross3(n, r));

    // The L. A long member parallel to the rotation axis at the SAD, and a
    // short radial member closing it onto the axis at the gantry face. Each
    // runs *past* the other's far face, so the corner block sits fully inside
    // both. Two interpenetrating convex parts are normally the one thing
    // painter's-algorithm sorting cannot handle; here it is safe precisely
    // because the overlap is total and the parts share a colour, so whichever
    // draws second repaints the same pixels.
    //
    // The head hangs on the long leg's free end, which is why **at gantry 0 the
    // L reads upside-down**: the head is above the patient, so the long leg is
    // the top stroke. It rights itself at gantry 180.
    let long_z0 = HEAD_HALF_N;
    let long_z1 = FACE_Z + ARM_HALF_T;
    let long_leg = obox(
        add3(scale3(r, sad), scale3(n, 0.5 * (long_z0 + long_z1))),
        scale3(r, ARM_HALF_T),
        scale3(w, HALF_W),
        scale3(n, 0.5 * (long_z1 - long_z0)),
    );
    let short_r1 = sad + ARM_HALF_T;
    let short_leg = obox(
        add3(scale3(r, 0.5 * short_r1), scale3(n, FACE_Z)),
        scale3(r, 0.5 * short_r1),
        scale3(w, HALF_W),
        scale3(n, ARM_HALF_T),
    );

    // The stand is built from the room's own axes, deliberately *not* from the
    // beam direction: it is the fixed thing the L turns inside, and it must
    // stay still while the gantry sweeps.
    let v = normalize3(up);
    let h = normalize3(cross3(n, v));
    let stand = obox(
        scale3(n, FACE_Z + ARM_HALF_T + STAND_HALF_N),
        scale3(v, STAND_HALF_V),
        scale3(h, STAND_HALF_H),
        scale3(n, STAND_HALF_N),
    );

    // Head and snout. The snout gives the head a front, so the beam direction
    // reads without relying on the translucent cone.
    let head = head_center(dir, sad);
    let head_box = obox(
        head,
        scale3(r, HEAD_HALF_R),
        scale3(w, HEAD_HALF_W),
        scale3(n, HEAD_HALF_N),
    );
    let snout_face = HEAD_HALF_R + 2.0 * SNOUT_HALF;
    let snout = obox(
        add3(head, scale3(r, -(HEAD_HALF_R + SNOUT_HALF))),
        scale3(r, SNOUT_HALF),
        scale3(w, SNOUT_HALF + 0.01),
        scale3(n, SNOUT_HALF + 0.01),
    );

    // The beam: a tapered hull from the snout's exit face to the isocenter —
    // the one part allowed to show what is behind it.
    let exit = add3(head, scale3(r, -snout_face));
    let mut beam = Vec::with_capacity(8);
    for (origin, hw, hn) in [(exit, 0.055, 0.055), ([0.0, 0.0, 0.0], 0.14, 0.14)] {
        for sw in [-1.0f32, 1.0] {
            for sn in [-1.0f32, 1.0] {
                beam.push(add3(origin, add3(scale3(w, sw * hw), scale3(n, sn * hn))));
            }
        }
    }

    vec![
        BodyPart {
            pts: stand,
            color: STAND_COLOR,
        },
        BodyPart {
            pts: long_leg,
            color: ARM_COLOR,
        },
        BodyPart {
            pts: short_leg,
            color: ARM_COLOR,
        },
        BodyPart {
            pts: head_box,
            color: HEAD_COLOR,
        },
        BodyPart {
            pts: snout,
            color: SNOUT_COLOR,
        },
        BodyPart {
            pts: beam,
            color: BEAM_COLOR,
        },
    ]
}

// ---------------------------------------------------------------------------
// The patient on the couch
// ---------------------------------------------------------------------------

/// The treated region's landmark on the figure's own long axis, patient-superior
/// positive — all of them at or above the figure's origin.
fn landmark_z(region: Option<BodyRegion>) -> f32 {
    match region {
        Some(BodyRegion::Head) => orientation_figure::HEAD_LANDMARK_Z,
        Some(BodyRegion::Torso) => orientation_figure::TORSO_LANDMARK_Z,
        // No region guessed: the placement this widget had before plan-27.
        Some(BodyRegion::Pelvis) | None => orientation_figure::PELVIS_LANDMARK_Z,
    }
}

/// How far the table top slides along the **room's** long axis so that `region`
/// sits at the isocenter.
///
/// For a head-first patient it is ≤ 0 — bringing a landmark down to the
/// isocenter retracts the couch, which is also the real movement: a head
/// treatment has the couch barely extended, a pelvis treatment pushed further
/// in. Feet first reverses it, because the same landmark now lies on the other
/// side of the isocenter, so the landmark is rotated into the room before its
/// sign is taken rather than assuming which way the patient's head points.
fn table_shift(region: Option<BodyRegion>, position: PatientPosition) -> f32 {
    -position.to_room([0.0, 0.0, landmark_z(region)])[2]
}

/// Mannequin, couch and pedestal at table 0 — the room frame and patient LPS
/// coincide there, so the plan-25 figure is used exactly as it is defined.
///
/// The table top and the patient on it slide by [`table_shift`] so that the
/// treated region is at the isocenter. **The pedestal does not move**: the base
/// is bolted to the floor and the top slides over it, which is what a
/// longitudinal couch position is — and it is also what stops the couch from
/// appearing to drift away from what holds it up.
///
/// **The couch top and the body slide rigidly and are never shortened.** They
/// simply leave the badge on the foot side, where the badge's own clip rect cuts
/// them — the room continuing past the frame, as a photograph of one would.
/// Cutting them in *world* space instead is what made a head plan look like a
/// torso on a stub of table: the cut landed exactly on the pedestal, so the
/// couch appeared to end at its own base.
///
/// The machine keeps its size across regions regardless, because
/// [`fit_envelope`] never looked at the body's actual extent — only at a fixed
/// envelope the machine lives in.
fn patient_parts(
    region: Option<BodyRegion>,
    body: FigureBody,
    position: PatientPosition,
) -> Vec<BodyPart> {
    let shift = table_shift(region, position);
    // The mannequin is defined in patient LPS and the scene is the room, so it
    // is rotated by the patient position on the way in — the one place in this
    // module where the two frames are not the same thing. **The couch below is
    // not rotated**: it is furniture, the pedestal end is bolted where it is,
    // and turning it with the patient would move the room instead of the body
    // on it.
    let mut parts: Vec<BodyPart> = orientation_figure::figure_parts(body)
        .iter()
        .map(|p| BodyPart {
            pts: p
                .pts
                .iter()
                .map(|&q| {
                    let r = position.to_room(q);
                    [r[0], r[1], r[2] + shift]
                })
                .collect(),
            color: p.color,
        })
        .collect();

    let span = (COUCH_HEAD_Z - COUCH_FOOT_Z) / COUCH_SEGMENTS as f32;
    for i in 0..COUCH_SEGMENTS {
        let z0 = COUCH_FOOT_Z + shift + span * i as f32;
        parts.push(BodyPart {
            pts: aabb(
                [-HALF_W, COUCH_TOP_Y, z0],
                [HALF_W, COUCH_BOTTOM_Y, z0 + span],
            ),
            color: COUCH_COLOR,
        });
    }
    parts.push(BodyPart {
        pts: aabb(
            [-PEDESTAL_HALF_X, COUCH_BOTTOM_Y, COUCH_FOOT_Z],
            [PEDESTAL_HALF_X, PEDESTAL_BOTTOM_Y, COUCH_FOOT_Z + 0.32],
        ),
        color: PEDESTAL_COLOR,
    });
    parts
}

// ---------------------------------------------------------------------------
// Arc track
// ---------------------------------------------------------------------------

const ARC_MAX_DASHES: usize = 15;

/// Angular intervals of the swept-range dashes, in gantry degrees.
///
/// Dashed and thin on purpose: a solid ring would put back the very thing that
/// made this widget's first draft read as a bore. Empty for a static beam, and
/// for one whose table angle moves — a non-coplanar arc turns the orbit plane
/// mid-delivery, so a track drawn in one plane would be a path the head never
/// took.
fn arc_dashes(beam: &RtPlanBeam) -> Vec<(f32, f32)> {
    let traj = beam.gantry_trajectory();
    let (Some(&g0), Some(&g1)) = (traj.deg.first(), traj.deg.last()) else {
        return Vec::new();
    };
    let sweep = g1 - g0;
    if sweep.abs() < 1.0 {
        return Vec::new();
    }
    let couch0 = traj.couch_deg.first().copied().unwrap_or(0.0);
    if traj.couch_deg.iter().any(|t| (t - couch0).abs() > 0.01) {
        return Vec::new();
    }
    let n = ((sweep.abs() / 24.0).ceil() as usize).clamp(2, ARC_MAX_DASHES);
    // 2n−1 equal slots with a dash on every even one: the first dash starts on
    // the beam's first control point and the last ends on its last.
    let slot = sweep / (2 * n - 1) as f32;
    (0..n)
        .map(|i| {
            let a = g0 + slot * (2 * i) as f32;
            (a, a + slot)
        })
        .collect()
}

/// The dashes as parts, on the head's path at the SAD.
fn arc_parts(dashes: &[(f32, f32)], sad: f32) -> Vec<BodyPart> {
    dashes
        .iter()
        .map(|&(a, b)| {
            let pa = head_center(bev::beam_direction(a, 0.0), sad);
            let pb = head_center(bev::beam_direction(b, 0.0), sad);
            let mid = scale3(add3(pa, pb), 0.5);
            let half = scale3(add3(pb, scale3(pa, -1.0)), 0.5);
            let radial = normalize3(mid);
            BodyPart {
                pts: obox(
                    mid,
                    half,
                    scale3(radial, 0.014),
                    scale3(normalize3(cross3(radial, half)), 0.014),
                ),
                color: ARC_COLOR,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Scene
// ---------------------------------------------------------------------------

/// The whole room at one control point.
#[allow(clippy::too_many_arguments)]
fn build_scene(
    gantry_deg: f32,
    table_deg: f32,
    sad: f32,
    arc: &[(f32, f32)],
    region: Option<BodyRegion>,
    body: FigureBody,
    position: PatientPosition,
) -> Vec<BodyPart> {
    // The table angle enters here and nowhere else. The longitudinal shift is
    // already baked into `patient_parts`, in the patient's own frame, so it
    // turns with the couch exactly as it should.
    let mut parts: Vec<BodyPart> = patient_parts(region, body, position)
        .into_iter()
        .map(|p| BodyPart {
            pts: p.pts.iter().map(|&v| rot_vertical(v, -table_deg)).collect(),
            color: p.color,
        })
        .collect();
    parts.extend(arc_parts(arc, sad));
    parts.extend(machine_parts(
        bev::beam_direction(gantry_deg, 0.0),
        [0.0, 0.0, 1.0],
        ROOM_UP,
        sad,
    ));
    parts
}

/// Points whose projected extent the badge is fitted to.
///
/// Deliberately *not* the scene's own extent: the machine moves, and a per-frame
/// fit would rescale the whole picture at every control point. This envelope —
/// the head's full orbit, the patient's swept cylinder, the stand — is the same
/// for every gantry and table angle, so the machine lands in the same place
/// every frame.
fn fit_envelope(sad: f32) -> Vec<[f32; 3]> {
    const N: usize = 16;
    // An N-gon inscribed in a circle stops short of it; bulge the samples so
    // the polygon contains the circle instead of the other way round.
    let bulge = (std::f32::consts::PI / N as f32).cos().recip();
    // The machine sweeps a cylinder about the rotation axis, from the head's
    // near face to the back of the stand.
    let machine_r = (sad + HEAD_HALF_R).hypot(HEAD_HALF_W.max(HALF_W)) * bulge;
    let machine_z = [-HEAD_HALF_N, FACE_Z + ARM_HALF_T + 2.0 * STAND_HALF_N];
    // The patient and couch sweep one about the room vertical, as the table
    // turns.
    let body_r = HALF_W.hypot(COUCH_FOOT_Z.abs().max(COUCH_HEAD_Z)) * bulge;
    let body_y = [-0.25, PEDESTAL_BOTTOM_Y];

    let mut pts = Vec::with_capacity(4 * N);
    for i in 0..N {
        let (sin, cos) = ((i as f32 / N as f32) * std::f32::consts::TAU).sin_cos();
        for z in machine_z {
            pts.push([machine_r * sin, machine_r * cos, z]);
        }
        for y in body_y {
            pts.push([body_r * sin, y, body_r * cos]);
        }
    }
    pts
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Bottom-right badge box for the MLC pane, sized to the pane: full size in a
/// large pane, shrunk in a small one, `None` when even the smallest badge would
/// cover too much of it.
pub(super) fn badge_rect(pane: Rect) -> Option<Rect> {
    let size = badge_size(pane.width().min(pane.height()))?;
    Some(orientation_figure::badge_rect_sized(pane, size))
}

/// Badge side length for a pane whose shorter side is `min_side`.
fn badge_size(min_side: f32) -> Option<f32> {
    let size = (min_side * MAX_PANE_FRACTION).min(BADGE_SIZE);
    (size >= MIN_BADGE_SIZE).then_some(size)
}

/// Badge for a plan shown without an image volume — the standalone MLC viewer,
/// which has the plan and nothing else: no structures, no series description, no
/// loaded patient beyond what the plan object itself states. Same room as the
/// MPR MLC pane's, placed in the bottom-right corner of `pane`; the body region
/// is guessed from the plan's own words alone, and the figure follows the plan's
/// PatientSex.
///
/// Draws nothing when the pane is too small to carry the badge — the caller
/// needs no size check of its own.
pub(crate) fn draw_for_plan(
    painter: &Painter,
    pane: Rect,
    plan: &RtPlan,
    beam: &RtPlanBeam,
    gantry_deg: f32,
    table_deg: f32,
) {
    // No image series here, so the plan's own patient setup is the only thing
    // that can say how the patient lies; HFS when it says nothing.
    let position = beam.patient_position.unwrap_or_default();
    let Some(badge) = badge_rect(pane) else {
        return;
    };
    let region = super::body_region::classify(&super::body_region::SiteEvidence::gather(
        Some(plan),
        &[],
        None,
    ));
    let body = FigureBody::for_identity(
        &plan.patient.sex,
        &plan.patient.id,
        &plan.patient.name,
        &plan.patient.birth_date,
    );
    draw(
        painter, badge, beam, gantry_deg, table_deg, region, body, position,
    );
}

/// Draws the room into `rect` for one control point of `beam`.
///
/// Painted only — no `allocate`, no `Sense` — so the badge can never take a
/// click from the pane's scroll-to-step-control-point handling.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    painter: &Painter,
    rect: Rect,
    beam: &RtPlanBeam,
    gantry_deg: f32,
    table_deg: f32,
    region: Option<BodyRegion>,
    body: FigureBody,
    position: PatientPosition,
) {
    // A missing or absurd SAD would otherwise put the head off the badge or
    // inside the patient; 1000 mm is the ordinary machine.
    let sad_mm = beam
        .source_axis_distance_mm
        .filter(|d| (200.0..=2500.0).contains(d))
        .unwrap_or(DEFAULT_SAD_MM);
    let sad = sad_mm * UNITS_PER_MM;

    // The badge is a window on the room, and the couch is longer than the
    // window: for a head plan it slides far enough that the patient's legs and
    // the foot of the table belong outside. Clipping here, at the frame, is what
    // lets them leave rather than be cut short in the world — and it is the only
    // thing keeping them off the aperture image the badge sits on. The machine
    // is inside the fit envelope at every angle, so it is never the thing the
    // frame cuts.
    let painter = painter.with_clip_rect(rect);

    let basis = ViewBasis::for_fixed_view(scale3(ROOM_EYE, -1.0), ROOM_UP);
    let scene = build_scene(
        gantry_deg,
        table_deg,
        sad,
        &arc_dashes(beam),
        region,
        body,
        position,
    );
    let Some(fit) =
        orientation_figure::draw_parts(&painter, rect, &basis, &scene, Some(&fit_envelope(sad)))
    else {
        return;
    };

    // Isocenter cross, in screen space and last: it must stay visible when the
    // arm is in front of it.
    let c = fit.to_screen(&basis, [0.0, 0.0, 0.0]);
    let arm = rect.width() * 0.035;
    let stroke = Stroke::new(1.2, ISO_COLOR);
    painter.line_segment(
        [Pos2::new(c.x - arm, c.y), Pos2::new(c.x + arm, c.y)],
        stroke,
    );
    painter.line_segment(
        [Pos2::new(c.x, c.y - arm), Pos2::new(c.x, c.y + arm)],
        stroke,
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RtControlPoint, RtPlanBeam};
    use crate::ui::mpr_viewer::geometry::dot3;

    const SAD: f32 = 1000.0 * UNITS_PER_MM;
    /// The scene tests are about the machine and the couch, not the mannequin;
    /// either body would do.
    const BODY: FigureBody = FigureBody::Male;
    const Z_AXIS: [f32; 3] = [0.0, 0.0, 1.0];
    /// Every figure placement, including "the plan did not say".
    const ALL_REGIONS: [Option<BodyRegion>; 4] = [
        None,
        Some(BodyRegion::Head),
        Some(BodyRegion::Torso),
        Some(BodyRegion::Pelvis),
    ];

    fn room_basis() -> ViewBasis {
        ViewBasis::for_fixed_view(scale3(ROOM_EYE, -1.0), ROOM_UP)
    }

    fn room_machine(gantry_deg: f32) -> Vec<BodyPart> {
        machine_parts(bev::beam_direction(gantry_deg, 0.0), Z_AXIS, ROOM_UP, SAD)
    }

    /// Mean of a part's points — the box centres, read back out of the built
    /// geometry rather than restated as constants.
    fn centroid(part: &BodyPart) -> [f32; 3] {
        let n = part.pts.len() as f32;
        part.pts.iter().fold([0.0; 3], |a, p| {
            [a[0] + p[0] / n, a[1] + p[1] / n, a[2] + p[2] / n]
        })
    }

    fn extent(part: &BodyPart, axis: [f32; 3]) -> (f32, f32) {
        part.pts.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &p| {
            let d = dot3(p, axis);
            (lo.min(d), hi.max(d))
        })
    }

    /// The position every test below is written for: head-first supine, where
    /// the room frame and patient LPS coincide. Non-HFS placement is pinned in
    /// `the_patient_turns_over_but_the_couch_does_not`.
    const HFS: PatientPosition = PatientPosition::Hfs;

    /// Index into [`machine_parts`]'s output.
    const LONG_LEG: usize = 1;
    const SHORT_LEG: usize = 2;
    const HEAD: usize = 3;

    fn beam_with(cps: Vec<(f32, f32, &str)>) -> RtPlanBeam {
        RtPlanBeam {
            number: 1,
            name: "t".into(),
            description: String::new(),
            treatment_machine_name: String::new(),
            source_axis_distance_mm: Some(1000.0),
            beam_type: String::new(),
            treatment_delivery_type: "TREATMENT".into(),
            mlc: None,
            control_points: cps
                .into_iter()
                .enumerate()
                .map(|(i, (g, couch, dir))| RtControlPoint {
                    index: i,
                    gantry_angle_deg: g,
                    gantry_rotation_direction: dir.into(),
                    collimator_angle_deg: 0.0,
                    patient_support_angle_deg: couch,
                    isocenter_mm: None,
                    jaws_x_mm: None,
                    jaws_y_mm: None,
                    mlc_leaf_positions_mm: Vec::new(),
                    cumulative_meterset_weight: None,
                    cumulative_dose_ref_coeff: None,
                })
                .collect(),
            final_cumulative_meterset_weight: None,
            beam_meterset: None,
            primary_dosimeter_unit: Some(crate::model::DosimeterUnit::Mu),
            beam_dose_gy: None,
            fractions: None,
            patient_position: None,
        }
    }

    /// The head is the source, at the distance the beam declares, in the
    /// direction the same function drives the beam-plane image with.

    #[test]
    fn badge_shrinks_with_the_pane_before_it_disappears() {
        // Large pane: full size.
        assert_eq!(badge_size(800.0), Some(BADGE_SIZE));
        // A split-layout pane under the full-size threshold still gets one.
        assert_eq!(badge_size(250.0), Some(125.0));
        // Only a really small pane loses it.
        assert_eq!(badge_size(2.0 * MIN_BADGE_SIZE - 1.0), None);
    }
    #[test]
    fn head_sits_at_the_sad_along_the_beam_direction() {
        for g in [0.0, 37.0, 90.0, 180.0, 271.0] {
            let dir = bev::beam_direction(g, 0.0);
            let head = centroid(&room_machine(g)[HEAD]);
            let want = scale3(dir, -SAD);
            for i in 0..3 {
                assert!(
                    (head[i] - want[i]).abs() < 1e-5,
                    "g={g}: head {head:?} != {want:?}"
                );
            }
            // ... and it really is one SAD away from the isocenter.
            let len = dot3(head, head).sqrt();
            assert!((len - SAD).abs() < 1e-5, "g={g}: |head| = {len}");
        }
    }

    /// The quickest check that a build is right: at gantry 0 the head is above
    /// the patient, so the long leg is the top stroke and the L reads
    /// upside-down. It rights itself at gantry 180. An ordinary-looking L at
    /// gantry 0 means the radial member is on the wrong end.
    #[test]
    fn the_l_is_upside_down_at_gantry_zero() {
        let basis = room_basis();
        let screen_y = |g: f32, part: usize| basis.screen_dir(centroid(&room_machine(g)[part]))[1];
        // Screen y grows downward.
        assert!(
            screen_y(0.0, LONG_LEG) < screen_y(0.0, SHORT_LEG),
            "gantry 0: the long leg must be the *top* stroke"
        );
        assert!(
            screen_y(180.0, LONG_LEG) > screen_y(180.0, SHORT_LEG),
            "gantry 180: the L must right itself"
        );
        // The head goes with the long leg: up at 0, down at 180.
        assert!(screen_y(0.0, HEAD) < 0.0 && screen_y(180.0, HEAD) > 0.0);
    }

    /// The corner overlap is total, which is what makes two interpenetrating
    /// convex parts safe under painter's-algorithm sorting.
    #[test]
    fn the_legs_overlap_completely_at_the_corner() {
        let parts = room_machine(0.0);
        let dir = bev::beam_direction(0.0, 0.0);
        let r = scale3(dir, -1.0);
        let w = normalize3(cross3(Z_AXIS, r));
        let (long, short) = (&parts[LONG_LEG], &parts[SHORT_LEG]);

        // Radially the long leg's cross-section lies inside the short leg's run.
        let (lr0, lr1) = extent(long, r);
        let (sr0, sr1) = extent(short, r);
        assert!(
            sr0 <= lr0 + 1e-6 && lr1 <= sr1 + 1e-6,
            "radial: {lr0}..{lr1} not inside {sr0}..{sr1}"
        );
        // Axially the short leg's cross-section lies inside the long leg's run.
        let (ln0, ln1) = extent(long, Z_AXIS);
        let (sn0, sn1) = extent(short, Z_AXIS);
        assert!(
            ln0 <= sn0 + 1e-6 && sn1 <= ln1 + 1e-6,
            "axial: {sn0}..{sn1} not inside {ln0}..{ln1}"
        );
        // Tangentially they are the same slab — and as wide as the couch.
        let (lw0, lw1) = extent(long, w);
        let (sw0, sw1) = extent(short, w);
        assert!((lw0 - sw0).abs() < 1e-6 && (lw1 - sw1).abs() < 1e-6);
        assert!((lw1 - lw0 - 2.0 * HALF_W).abs() < 1e-6);
    }

    /// The table angle turns the patient, not the beam.
    #[test]
    fn the_table_angle_leaves_the_machine_alone() {
        for t in [0.0, 15.0, 90.0, -30.0, 180.0] {
            for g in [0.0, 45.0, 200.0] {
                let a = centroid(
                    &build_scene(g, 0.0, SAD, &[], None, BODY, HFS)
                        [patient_parts(None, BODY, HFS).len() + HEAD],
                );
                let b = centroid(
                    &build_scene(g, t, SAD, &[], None, BODY, HFS)
                        [patient_parts(None, BODY, HFS).len() + HEAD],
                );
                for i in 0..3 {
                    assert!((a[i] - b[i]).abs() < 1e-5, "g={g} t={t}: head moved");
                }
            }
        }
    }

    /// The two frames are the same rigid scene: rotating the room-frame model
    /// by `+t` about the room vertical reproduces the patient-frame one, where
    /// the patient stands still and the gantry's orbit plane tilts. This is the
    /// test that catches a table angle applied twice.
    #[test]
    fn the_room_frame_is_the_patient_frame_rotated() {
        // Run it for every figure placement too: the longitudinal shift must
        // ride along inside the patient's frame and not leak into the machine.
        for region in ALL_REGIONS {
            for t in [0.0, 15.0, 90.0, -30.0, 180.0] {
                for g in [0.0, 45.0, 200.0, 359.0] {
                    let room = build_scene(g, t, SAD, &[], region, BODY, HFS);
                    // Patient frame: the body is unmoved and the whole machine
                    // — orbit axis and room vertical included — is turned by t.
                    let mut patient = patient_parts(region, BODY, HFS);
                    patient.extend(machine_parts(
                        bev::beam_direction(g, t),
                        rot_vertical(Z_AXIS, t),
                        rot_vertical(ROOM_UP, t),
                        SAD,
                    ));
                    assert_eq!(room.len(), patient.len());
                    for (i, (r, p)) in room.iter().zip(patient.iter()).enumerate() {
                        for (a, b) in r.pts.iter().zip(p.pts.iter()) {
                            let a = rot_vertical(*a, t);
                            for k in 0..3 {
                                assert!(
                                    (a[k] - b[k]).abs() < 1e-4,
                                    "{region:?} g={g} t={t} part {i}: {a:?} != {b:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_arc_track_ends_on_the_first_and_last_control_point() {
        let beam = beam_with(vec![
            (181.0, 0.0, "CW"),
            (270.0, 0.0, "CW"),
            (359.0, 0.0, "CW"),
        ]);
        let dashes = arc_dashes(&beam);
        assert!(!dashes.is_empty());
        assert!((dashes[0].0 - 181.0).abs() < 1e-3, "{dashes:?}");
        assert!(
            (dashes[dashes.len() - 1].1 - 359.0).abs() < 1e-3,
            "{dashes:?}"
        );
        assert!(dashes.len() <= ARC_MAX_DASHES);
        // Dashes, not a ring: the gaps are as wide as the dashes.
        for w in dashes.windows(2) {
            assert!((w[1].0 - w[0].1 - (w[0].1 - w[0].0)).abs() < 1e-3);
        }
        // A counter-clockwise beam sweeps the other way, and still ends on its
        // last control point.
        let ccw = beam_with(vec![
            (179.0, 0.0, "CC"),
            (90.0, 0.0, "CC"),
            (1.0, 0.0, "CC"),
        ]);
        let dashes = arc_dashes(&ccw);
        assert!(
            dashes[0].0 > dashes[0].1,
            "CC must sweep downward: {dashes:?}"
        );
        assert!(
            (dashes[dashes.len() - 1].1 - 1.0).abs() < 1e-3,
            "{dashes:?}"
        );
    }

    /// The head really does travel along the track.
    #[test]
    fn the_arc_dashes_sit_on_the_heads_path() {
        let beam = beam_with(vec![(0.0, 0.0, "CW"), (180.0, 0.0, "CW")]);
        for part in arc_parts(&arc_dashes(&beam), SAD) {
            for p in &part.pts {
                let radius = dot3(*p, *p).sqrt();
                assert!((radius - SAD).abs() < 0.05, "dash point at radius {radius}");
            }
        }
    }

    #[test]
    fn a_static_beam_and_a_non_coplanar_arc_get_no_track() {
        assert!(arc_dashes(&beam_with(vec![(90.0, 0.0, "NONE")])).is_empty());
        assert!(
            arc_dashes(&beam_with(vec![(90.0, 0.0, "NONE"), (90.0, 0.0, "NONE")])).is_empty(),
            "a beam that does not move has no swept range"
        );
        assert!(
            arc_dashes(&beam_with(vec![(0.0, 0.0, "CW"), (90.0, 45.0, "CW")])).is_empty(),
            "the couch turns mid-delivery: the track would be a path the head never took"
        );
    }

    /// The gantry reads as a clock at *every* table angle — the whole point of
    /// fixing the camera in the room.
    #[test]
    fn the_gantry_maps_to_a_clock_face() {
        let basis = room_basis();
        for t in [0.0, 45.0, 90.0] {
            for (g, want) in [
                (0.0, [0.0f32, -1.0]),
                (90.0, [1.0, 0.0]),
                (180.0, [0.0, 1.0]),
                (270.0, [-1.0, 0.0]),
            ] {
                let head = centroid(
                    &build_scene(g, t, SAD, &[], None, BODY, HFS)
                        [patient_parts(None, BODY, HFS).len() + HEAD],
                );
                let d = basis.screen_dir(head);
                let len = (d[0] * d[0] + d[1] * d[1]).sqrt();
                assert!(
                    d[0] * want[0] + d[1] * want[1] > 0.55 * len,
                    "g={g} t={t}: head projects to {d:?}, wanted {want:?}"
                );
            }
        }
    }

    /// The fit envelope is what keeps the machine still between control points
    /// — and, since plan-27, the same size in a head plan as in a pelvis one.
    #[test]
    fn the_fit_envelope_contains_the_scene_at_every_angle_and_placement() {
        let basis = room_basis();
        let env = fit_envelope(SAD);
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for &p in &env {
            let d = basis.screen_dir(p);
            x0 = x0.min(d[0]);
            x1 = x1.max(d[0]);
            y0 = y0.min(d[1]);
            y1 = y1.max(d[1]);
        }
        // The machine — every part of it, at every angle — must stay inside,
        // because the envelope is what the badge is fitted to and anything
        // outside it is cut off by the frame. The *body* is allowed out: a
        // head plan slides the couch far enough that the legs leave the badge
        // on purpose.
        for g in [0.0, 60.0, 137.0, 180.0, 300.0] {
            for part in machine_parts(bev::beam_direction(g, 0.0), Z_AXIS, ROOM_UP, SAD) {
                for p in &part.pts {
                    let d = basis.screen_dir(*p);
                    assert!(
                        d[0] >= x0 - 1e-3
                            && d[0] <= x1 + 1e-3
                            && d[1] >= y0 - 1e-3
                            && d[1] <= y1 + 1e-3,
                        "machine at g={g}: {d:?} outside [{x0}..{x1}] x [{y0}..{y1}]"
                    );
                }
            }
        }
        // The placement the widget falls back to must also fit entirely: an
        // unclassified plan is never clipped, so it looks exactly as it did
        // before plan-27.
        for t in [0.0, 45.0, 90.0, 270.0] {
            for part in build_scene(0.0, t, SAD, &[], None, BODY, HFS) {
                for p in &part.pts {
                    let d = basis.screen_dir(*p);
                    assert!(
                        d[0] >= x0 - 1e-3
                            && d[0] <= x1 + 1e-3
                            && d[1] >= y0 - 1e-3
                            && d[1] <= y1 + 1e-3,
                        "unshifted body at t={t}: {d:?} outside [{x0}..{x1}] x [{y0}..{y1}]"
                    );
                }
            }
        }
    }

    /// The patient position turns the **mannequin** and nothing else.
    ///
    /// The couch is furniture: its pedestal is bolted to the far end of the
    /// room, so turning it with the patient would rotate the room instead of
    /// the body lying in it — and the badge would stop showing which end of the
    /// patient the gantry is at, which for a feet-first plan is the whole
    /// question.
    #[test]
    fn the_patient_turns_over_but_the_couch_does_not() {
        let hfs = patient_parts(None, BODY, HFS);
        let ffs = patient_parts(None, BODY, PatientPosition::Ffs);
        let figure = orientation_figure::figure_parts(BODY).len();
        assert_eq!(hfs.len(), ffs.len());

        // Feet first is the patient turned 180° about the room vertical: the
        // long axis and the lateral axis both negate, the vertical does not.
        for (h, f) in hfs.iter().zip(&ffs).take(figure) {
            for (p, q) in h.pts.iter().zip(&f.pts) {
                assert!(
                    (q[0] + p[0]).abs() < 1e-6
                        && (q[1] - p[1]).abs() < 1e-6
                        && (q[2] + p[2]).abs() < 1e-6,
                    "figure point {p:?} should have become its mirror, got {q:?}"
                );
            }
        }
        for (h, f) in hfs.iter().zip(&ffs).skip(figure) {
            assert_eq!(h.pts, f.pts, "the couch moved with the patient");
        }

        // The crown is at the far end of the couch for HFS and at the near end
        // for FFS — the picture the badge exists to give.
        let crown = |parts: &[BodyPart]| {
            parts[..figure]
                .iter()
                .flat_map(|p| p.pts.iter())
                .fold(f32::MIN, |a, p| a.max(p[2]))
        };
        assert!(crown(&hfs) > 0.0, "HFS crown is not at +z");
        assert!(crown(&ffs) < crown(&hfs), "FFS crown did not change ends");
    }

    /// The couch slides the *other* way for a feet-first patient: the landmark
    /// it has to bring to the isocenter now lies on the other side of it.
    #[test]
    fn the_table_shift_follows_the_head_end() {
        for region in [BodyRegion::Head, BodyRegion::Torso] {
            let hfs = table_shift(Some(region), HFS);
            let ffs = table_shift(Some(region), PatientPosition::Ffs);
            assert!(hfs < 0.0, "{region:?}: HFS shift should retract the couch");
            assert!(
                (hfs + ffs).abs() < 1e-6,
                "{region:?}: FFS shift {ffs} should be the negation of {hfs}"
            );
        }
    }

    /// The patient still faces up off the couch, and the couch is under them.
    #[test]
    fn the_patient_lies_supine_on_the_couch_at_table_zero() {
        let parts = patient_parts(None, BODY, HFS);
        let figure = orientation_figure::figure_parts(BODY).len();
        let couch = &parts[figure];
        let (cy0, _) = extent(couch, [0.0, 1.0, 0.0]);
        // Room vertical is −y, so "under the patient" is a larger y.
        let back = parts[..figure]
            .iter()
            .flat_map(|p| p.pts.iter())
            .fold(f32::MIN, |a, p| a.max(p[1]));
        assert!(
            cy0 >= back - 1e-3,
            "couch top {cy0} is inside the patient {back}"
        );
    }

    // ── Figure placement (plan-27) ──────────────────────────────────────────

    /// The point of the whole exercise: the guessed region ends up *at* the
    /// isocenter, which is the origin.
    #[test]
    fn the_landmark_lands_on_the_isocenter() {
        for (region, landmark) in [
            (BodyRegion::Head, orientation_figure::HEAD_LANDMARK_Z),
            (BodyRegion::Torso, orientation_figure::TORSO_LANDMARK_Z),
            (BodyRegion::Pelvis, orientation_figure::PELVIS_LANDMARK_Z),
        ] {
            let shifted = landmark + table_shift(Some(region), HFS);
            assert!(shifted.abs() < 1e-6, "{region:?}: landmark at {shifted}");
        }
    }

    /// No region guessed must be byte-for-byte the picture from before
    /// plan-27 — the "changed nothing for plans it cannot classify" guarantee.
    #[test]
    fn an_unguessed_region_is_the_pelvis_placement() {
        assert_eq!(table_shift(None, HFS), 0.0);
        let unknown = patient_parts(None, BODY, HFS);
        let pelvis = patient_parts(Some(BodyRegion::Pelvis), BODY, HFS);
        assert_eq!(unknown.len(), pelvis.len());
        for (a, b) in unknown.iter().zip(pelvis.iter()) {
            assert_eq!(a.pts, b.pts);
        }
        assert_eq!(
            unknown.len(),
            orientation_figure::figure_parts(BODY).len() + COUCH_SEGMENTS + 1
        );
    }

    /// The table top slides; the base stays bolted to the floor.
    #[test]
    fn the_pedestal_does_not_move_with_the_table_top() {
        let pedestal = |region| {
            let parts = patient_parts(region, BODY, HFS);
            centroid(&parts[parts.len() - 1])
        };
        let fixed = pedestal(None);
        for region in [BodyRegion::Head, BodyRegion::Torso] {
            let moved = pedestal(Some(region));
            for i in 0..3 {
                assert!((fixed[i] - moved[i]).abs() < 1e-6, "{region:?}");
            }
        }
        // The couch top, in contrast, retracts — rigidly. Shortening it is what
        // made a head plan look like a torso on a stub of table, so both ends
        // must move by the same amount.
        for region in [BodyRegion::Head, BodyRegion::Torso] {
            let parts = patient_parts(Some(region), BODY, HFS);
            let slabs = &parts[parts.len() - COUCH_SEGMENTS - 1..parts.len() - 1];
            let ends = |slabs: &[BodyPart]| {
                slabs
                    .iter()
                    .flat_map(|p| p.pts.iter())
                    .fold((f32::MAX, f32::MIN), |(lo, hi), p| {
                        (lo.min(p[2]), hi.max(p[2]))
                    })
            };
            let (foot, head) = ends(slabs);
            let shift = table_shift(Some(region), HFS);
            assert!(head < COUCH_HEAD_Z, "{region:?}: couch did not retract");
            assert!(
                (head - (COUCH_HEAD_Z + shift)).abs() < 1e-5
                    && (foot - (COUCH_FOOT_Z + shift)).abs() < 1e-5,
                "{region:?}: couch slid by {:.3} at the head and {:.3} at the foot, \
                 not rigidly by {shift:.3}",
                head - COUCH_HEAD_Z,
                foot - COUCH_FOOT_Z
            );
        }
    }

    /// The body keeps every part and every dimension it had — only its position
    /// changes. Nothing is dropped and nothing is flattened onto a cut plane;
    /// the badge's clip rect is what removes what leaves the frame.
    #[test]
    fn the_body_slides_whole() {
        let base = patient_parts(None, BODY, HFS);
        for region in ALL_REGIONS {
            let parts = patient_parts(region, BODY, HFS);
            assert_eq!(parts.len(), base.len(), "{region:?}: a part went missing");
            let shift = table_shift(region, HFS);
            for (moved, orig) in parts.iter().zip(base.iter()) {
                for (m, o) in moved.pts.iter().zip(orig.pts.iter()) {
                    // The pedestal is the one part that does not move; every
                    // other point moves by exactly the shift.
                    let dz = m[2] - o[2];
                    assert!(
                        (dz - shift).abs() < 1e-6 || dz == 0.0,
                        "{region:?}: point moved by {dz}, not {shift}"
                    );
                    assert!((m[0] - o[0]).abs() < 1e-6 && (m[1] - o[1]).abs() < 1e-6);
                }
            }
        }
    }
}
