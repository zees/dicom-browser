//! Patient orientation figure — the small mannequin badge drawn in the corner
//! of the MPR viewports and the 3D pane.
//!
//! The figure is a set of convex parts defined **once** in normalized DICOM
//! LPS (`+x` = patient Left, `+y` = Posterior, `+z` = Superior; crown at
//! `z = +1`, soles at `z = −1`). Nothing about the geometry is per-view: a
//! viewport supplies a [`ViewBasis`] (screen-right / screen-up, both in
//! patient LPS) and the renderer projects, hulls, depth-sorts and fills.
//!
//! [`ViewBasis`] is also what produces the anatomical edge letters
//! (`orientation_labels_for_plane` in `viewport_render::labels`) and the six
//! orbiting letters in the 3D pane, so the figure and the letters cannot
//! disagree — there is one derivation, not two.
//!
//! Three landmarks carry a fixed tint (nose blue, and one red and one green
//! hand). The tint is a second channel on top of position, never a replacement
//! for it, and the tinted points are exactly the ones the handedness tests
//! assert on. Which hand is red is a convention rather than a standard, so it
//! is a setting — see [`FigureHandColors`] and [`set_hand_colors`]; it swaps
//! two colours and nothing else.
//!
//! There are two bodies — see [`FigureBody`] — differing only in two domes on
//! the chest. Everything the orientation cues rest on is shared between them.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use egui::{Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, epaint::Vertex};

use super::geometry::{cross3, dot3, normalize3};
use super::types::{PatientInfo, Plane};
use crate::config::FigureHandColors;

// ---------------------------------------------------------------------------
// View basis
// ---------------------------------------------------------------------------

/// The screen axes of a view, expressed in patient LPS.
///
/// `s` points along screen-right and `u` along screen-up; the into-the-screen
/// direction is `cross(u, s)`. A patient-space vector `v` therefore projects
/// to screen `(dot(v, s), -dot(v, u))` — the y negation because screen y grows
/// downward while `u` is world-up.
#[derive(Clone, Copy, Debug)]
pub(super) struct ViewBasis {
    pub s: [f32; 3],
    pub u: [f32; 3],
}

impl ViewBasis {
    /// Basis of one of the three MPR viewports, from the Image Orientation
    /// Patient cosines.
    ///
    /// Mirrors what the viewport actually blits: `PlaneBasis::for_plane` picks
    /// the in-plane axes and `draw_viewport_image` then v-flips coronal and
    /// sagittal, which is the `down = −normal` folded in here.
    pub(super) fn for_plane(plane: Plane, iop: [f32; 6]) -> Self {
        let col_dir = normalize3([iop[0], iop[1], iop[2]]);
        let row_dir = normalize3([iop[3], iop[4], iop[5]]);
        let normal = normalize3(cross3(col_dir, row_dir));
        // Degenerate IOP (collinear cosines) — fall back to identity, same as
        // `PlaneBasis::for_plane`.
        let (col_dir, row_dir, normal) = if dot3(normal, normal) < 0.5 {
            ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])
        } else {
            (col_dir, row_dir, normal)
        };
        let (right, down) = match plane {
            Plane::Axial => (col_dir, row_dir),
            Plane::Coronal => (col_dir, neg(normal)),
            Plane::Sagittal => (row_dir, neg(normal)),
        };
        Self {
            s: right,
            u: neg(down),
        }
    }

    /// Basis of the 3D pane's orbit camera. Mirrors the right-handed look-at in
    /// `three_d::camera::build_view_proj`, whose world-up is locked to patient
    /// `+z` (superior).
    pub(super) fn for_camera(target: [f32; 3], camera_pos: [f32; 3]) -> Self {
        let f = normalize3([
            target[0] - camera_pos[0],
            target[1] - camera_pos[1],
            target[2] - camera_pos[2],
        ]);
        let s = normalize3(cross3(f, [0.0, 0.0, 1.0]));
        Self { s, u: cross3(s, f) }
    }

    /// Basis of a camera aimed along `dir` with an explicit world-up.
    ///
    /// The same construction as [`Self::for_camera`], but without its lock to
    /// patient `+z`: a room camera (`linac_room`) looks nearly along the patient
    /// axis, where that lock is degenerate, and its up vector is the *room*
    /// vertical rather than patient-superior.
    pub(super) fn for_fixed_view(dir: [f32; 3], up: [f32; 3]) -> Self {
        let f = normalize3(dir);
        let s = normalize3(cross3(f, up));
        Self { s, u: cross3(s, f) }
    }

    /// Screen-space direction of a patient-space vector, in viewport pixels'
    /// sense (x right, y **down**).
    pub(super) fn screen_dir(&self, v: [f32; 3]) -> [f32; 2] {
        [dot3(v, self.s), -dot3(v, self.u)]
    }

    /// Into-the-screen direction; larger `dot` = farther from the viewer.
    pub(super) fn forward(&self) -> [f32; 3] {
        cross3(self.u, self.s)
    }
}

#[inline]
fn neg(v: [f32; 3]) -> [f32; 3] {
    [-v[0], -v[1], -v[2]]
}

// ---------------------------------------------------------------------------
// Figure geometry
// ---------------------------------------------------------------------------

// Landmarks. These are the points the handedness tests assert on, and the
// tinted parts are built around them, so a test failure and a visibly wrong
// badge are the same event.
const NOSE_TIP: [f32; 3] = [0.0, -0.150, 0.858];
const HEAD_CENTER: [f32; 3] = [0.0, -0.005, 0.850];
const HAND_LEFT: [f32; 3] = [0.306, -0.022, -0.030];
const HAND_RIGHT: [f32; 3] = [-0.306, -0.022, -0.030];
const HAND_HALF: [f32; 3] = [0.040, 0.050, 0.048];
/// Breast domes, on the chest's anterior surface, for a female figure. The flat
/// face sits just *inside* the torso so the dome can never float, and the tip
/// clears the chest wall by 0.03 while staying behind the nose — proud enough
/// to read as a silhouette, not so proud that it competes with the landmark
/// that carries the A-P direction.
const BREAST_CENTER: [f32; 3] = [0.085, -0.108, 0.470];
const BREAST_RADII: [f32; 3] = [0.065, 0.040, 0.065];
/// Top and bottom of the torso's cross-section stack (shoulders → hips).
const TORSO_TOP_Z: f32 = 0.645;
const TORSO_BOTTOM_Z: f32 = 0.020;

// Superior–inferior landmarks, for callers that slide the figure against
// something else — the linac room moves the couch so that one of these sits at
// the isocenter. They live here, with the geometry they are read off, so a
// reshaped mannequin takes them with it.

/// Mid-skull.
pub(super) const HEAD_LANDMARK_Z: f32 = HEAD_CENTER[2];
/// Middle of the torso: lower thorax / upper abdomen.
pub(super) const TORSO_LANDMARK_Z: f32 = 0.5 * (TORSO_TOP_Z + TORSO_BOTTOM_Z);
/// The figure's own origin, level with the hips.
pub(super) const PELVIS_LANDMARK_Z: f32 = 0.0;

const BODY_COLOR: Color32 = Color32::from_rgb(226, 218, 200);
const NOSE_COLOR: Color32 = Color32::from_rgb(96, 156, 255);
const HAND_GREEN: Color32 = Color32::from_rgb(72, 214, 126);
const HAND_RED: Color32 = Color32::from_rgb(246, 96, 82);

// ---------------------------------------------------------------------------
// Hand-tint convention
// ---------------------------------------------------------------------------
//
// Process-global, like `ui::text_colors`: which hand is red is one preference
// for the whole application, not a property of a view, and every badge on
// screen must agree. [`set_hand_colors`] is called at startup and again
// whenever the settings dialog applies, so the change is live on the next
// frame.

static RED_ON_LEFT: AtomicBool = AtomicBool::new(false);

/// Set the hand-tint convention every figure is drawn with.
pub fn set_hand_colors(c: FigureHandColors) {
    RED_ON_LEFT.store(c == FigureHandColors::RedLeft, Ordering::Relaxed);
}

/// The convention currently in force.
pub(super) fn hand_colors() -> FigureHandColors {
    if RED_ON_LEFT.load(Ordering::Relaxed) {
        FigureHandColors::RedLeft
    } else {
        FigureHandColors::RedRight
    }
}

/// The two hand tints as `(left, right)`.
fn hand_tints(c: FigureHandColors) -> (Color32, Color32) {
    match c {
        FigureHandColors::RedRight => (HAND_GREEN, HAND_RED),
        FigureHandColors::RedLeft => (HAND_RED, HAND_GREEN),
    }
}

/// One convex part of a badge scene: a point cloud whose 2-D hull is filled.
///
/// `color`'s alpha survives shading, so a part can be translucent (the linac
/// room's beam is) — every other part is opaque and the painter's-algorithm
/// sort is what makes them read as solid.
pub(super) struct BodyPart {
    pub(super) pts: Vec<[f32; 3]>,
    pub(super) color: Color32,
}

/// Axis-aligned box as its 8 corners.
fn cuboid(c: [f32; 3], h: [f32; 3]) -> Vec<[f32; 3]> {
    let mut pts = Vec::with_capacity(8);
    for sx in [-1.0, 1.0] {
        for sy in [-1.0, 1.0] {
            for sz in [-1.0, 1.0] {
                pts.push([c[0] + sx * h[0], c[1] + sy * h[1], c[2] + sz * h[2]]);
            }
        }
    }
    pts
}

/// Limb segment `a → b` with a square cross-section of half-width `r`.
fn limb(a: [f32; 3], b: [f32; 3], r: f32) -> Vec<[f32; 3]> {
    let mut pts = Vec::with_capacity(8);
    for e in [a, b] {
        for sx in [-1.0, 1.0] {
            for sy in [-1.0, 1.0] {
                pts.push([e[0] + sx * r, e[1] + sy * r, e[2]]);
            }
        }
    }
    pts
}

/// Latitude/longitude sample of an ellipsoid — the hull of these points is a
/// good enough sphere at badge size.
fn ellipsoid(c: [f32; 3], r: [f32; 3]) -> Vec<[f32; 3]> {
    let mut pts = Vec::new();
    for i in 0..=4 {
        let phi = (i as f32 / 4.0) * std::f32::consts::PI;
        let rings = if i == 0 || i == 4 { 1 } else { 8 };
        for j in 0..rings {
            let th = (j as f32 / rings as f32) * std::f32::consts::TAU;
            pts.push([
                c[0] + r[0] * phi.sin() * th.cos(),
                c[1] + r[1] * phi.sin() * th.sin(),
                c[2] + r[2] * phi.cos(),
            ]);
        }
    }
    pts
}

/// Anterior half of an ellipsoid: a dome bulging toward the patient's front,
/// with its flat face in the plane `y = c[1]`.
fn dome_anterior(c: [f32; 3], r: [f32; 3]) -> Vec<[f32; 3]> {
    ellipsoid(c, r)
        .into_iter()
        .filter(|p| p[1] <= c[1] + 1e-6)
        .collect()
}

fn mirror_x(pts: &[[f32; 3]]) -> Vec<[f32; 3]> {
    pts.iter().map(|p| [-p[0], p[1], p[2]]).collect()
}

/// Which body the badge draws.
///
/// The figure is a schematic of the patient in the room, so it follows
/// PatientSex (0010,0040) — and only that: nothing here infers anything from
/// the image, and there are only two shapes to draw. `O`, an absent value and
/// anything unrecognised get a **coin flip** rather than a fixed default, so
/// the badge never quietly asserts a sex the data does not state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum FigureBody {
    #[default]
    Male,
    Female,
}

/// Seeds the coin flip. Random per process — the point of the flip — but fixed
/// *within* one, which is what stops the badge flickering: it is redrawn every
/// frame, in three panes at once, and all of them must land on the same body
/// for as long as the patient is on screen.
static COIN: LazyLock<RandomState> = LazyLock::new(RandomState::new);

impl FigureBody {
    /// The body to draw for a patient.
    ///
    /// `M` and `F` are taken at face value, case- and whitespace-insensitively,
    /// because the tag is hand-written often enough. Everything else — `O`,
    /// empty, junk — is decided by a coin flip keyed on the patient's identity,
    /// so two patients who both fail to state a sex do not have to agree, and
    /// one patient looks the same everywhere for the whole session.
    pub(super) fn for_patient(patient: &PatientInfo) -> Self {
        Self::for_identity(
            &patient.sex,
            &patient.id,
            &patient.name,
            &patient.birth_date,
        )
    }

    /// As [`Self::for_patient`], from the raw Patient module values. Used where
    /// the patient is known only from the object at hand (the standalone MLC
    /// viewer, which has nothing but the plan) rather than from a loaded volume.
    pub(super) fn for_identity(sex: &str, id: &str, name: &str, birth_date: &str) -> Self {
        let sex = sex.trim();
        if sex.eq_ignore_ascii_case("F") {
            return Self::Female;
        }
        if sex.eq_ignore_ascii_case("M") {
            return Self::Male;
        }
        let mut hasher = COIN.build_hasher();
        id.hash(&mut hasher);
        name.hash(&mut hasher);
        birth_date.hash(&mut hasher);
        if hasher.finish().is_multiple_of(2) {
            Self::Male
        } else {
            Self::Female
        }
    }
}

/// One built figure per (body, hand-tint convention). Four small point clouds,
/// each built once — cheaper and simpler than recolouring parts per frame, and
/// it keeps [`BodyPart`] a plain "points plus colour" for the linac room.
static FIGURES: LazyLock<[Vec<BodyPart>; 4]> = LazyLock::new(|| {
    [
        build_figure(FigureBody::Male, FigureHandColors::RedRight),
        build_figure(FigureBody::Male, FigureHandColors::RedLeft),
        build_figure(FigureBody::Female, FigureHandColors::RedRight),
        build_figure(FigureBody::Female, FigureHandColors::RedLeft),
    ]
});

/// The mannequin's parts, in normalized patient LPS, tinted per the convention
/// currently in force — the linac room stands the same body on its couch.
pub(super) fn figure_parts(body: FigureBody) -> &'static [BodyPart] {
    figure_parts_with(body, hand_colors())
}

/// [`figure_parts`] with the convention named explicitly.
pub(super) fn figure_parts_with(body: FigureBody, hands: FigureHandColors) -> &'static [BodyPart] {
    let i = match body {
        FigureBody::Male => 0,
        FigureBody::Female => 2,
    } + match hands {
        FigureHandColors::RedRight => 0,
        FigureHandColors::RedLeft => 1,
    };
    &FIGURES[i]
}

fn build_figure(body: FigureBody, hands: FigureHandColors) -> Vec<BodyPart> {
    // Torso: one convex hull through four cross-sections (shoulders, chest,
    // waist, hips).
    let mut torso = Vec::with_capacity(16);
    for (z, hx, hy) in [
        (TORSO_TOP_Z, 0.215, 0.100),
        (0.450, 0.200, 0.118),
        (0.245, 0.150, 0.098),
        (TORSO_BOTTOM_Z, 0.172, 0.104),
    ] {
        for sx in [-1.0f32, 1.0] {
            for sy in [-1.0f32, 1.0] {
                torso.push([sx * hx, sy * hy, z]);
            }
        }
    }

    // Nose wedge — the anterior cue. Without it the head is a sphere and the
    // A/P axis is unreadable in the axial view.
    let nose = vec![
        NOSE_TIP,
        [0.030, -0.088, 0.828],
        [-0.030, -0.088, 0.828],
        [0.0, -0.088, 0.898],
        [0.0, -0.082, 0.800],
    ];

    // Patient's right side (−x). The left side is the mirror image.
    const HAND: usize = 2;
    let right_side = [
        limb([-0.230, 0.0, 0.600], [-0.278, 0.0, 0.300], 0.052), // upper arm
        limb([-0.278, 0.0, 0.300], [-0.302, -0.010, 0.030], 0.042), // forearm
        cuboid(HAND_RIGHT, HAND_HALF),                           // hand
        limb([-0.095, 0.0, 0.010], [-0.118, 0.0, -0.450], 0.075), // thigh
        limb([-0.118, 0.0, -0.450], [-0.118, 0.0, -0.870], 0.055), // shin
        cuboid([-0.118, -0.055, -0.945], [0.055, 0.098, 0.052]), // foot, toes anterior
    ];

    let mut parts = vec![
        BodyPart {
            pts: ellipsoid(HEAD_CENTER, [0.115, 0.135, 0.150]),
            color: BODY_COLOR,
        },
        BodyPart {
            pts: nose,
            color: NOSE_COLOR,
        },
        BodyPart {
            pts: cuboid([0.0, 0.0, 0.700], [0.055, 0.055, 0.052]),
            color: BODY_COLOR,
        },
        BodyPart {
            pts: torso,
            color: BODY_COLOR,
        },
    ];
    if body == FigureBody::Female {
        // Two domes on the chest, in the body's own colour — so where they sink
        // into the torso, whichever draws second repaints the same pixels and
        // the overlap cannot show. Same argument as the linac room's gantry
        // corner.
        for side in [1.0, -1.0] {
            let c = [side * BREAST_CENTER[0], BREAST_CENTER[1], BREAST_CENTER[2]];
            parts.push(BodyPart {
                pts: dome_anterior(c, BREAST_RADII),
                color: BODY_COLOR,
            });
        }
    }
    for (i, pts) in right_side.iter().enumerate() {
        // The hands are built from the landmark constants directly rather than
        // by mirroring, so the tinted parts *are* the points the handedness
        // tests assert on.
        let (left_pts, left_color, right_color) = if i == HAND {
            let (left, right) = hand_tints(hands);
            (cuboid(HAND_LEFT, HAND_HALF), left, right)
        } else {
            (mirror_x(pts), BODY_COLOR, BODY_COLOR)
        };
        parts.push(BodyPart {
            pts: left_pts,
            color: left_color,
        });
        parts.push(BodyPart {
            pts: pts.clone(),
            color: right_color,
        });
    }
    parts
}

// ---------------------------------------------------------------------------
// Projection
// ---------------------------------------------------------------------------

/// 2-D convex hull (Andrew's monotone chain), counter-clockwise in a
/// y-down coordinate system.
fn convex_hull(mut pts: Vec<[f32; 2]>) -> Vec<[f32; 2]> {
    if pts.len() < 3 {
        return pts;
    }
    pts.sort_by(|a, b| {
        a[0].partial_cmp(&b[0])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a[1].partial_cmp(&b[1]).unwrap_or(std::cmp::Ordering::Equal))
    });
    let turn = |o: [f32; 2], a: [f32; 2], b: [f32; 2]| {
        (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
    };
    let mut lower: Vec<[f32; 2]> = Vec::with_capacity(pts.len());
    for &p in &pts {
        while lower.len() >= 2 && turn(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper: Vec<[f32; 2]> = Vec::with_capacity(pts.len());
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && turn(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

struct ProjectedPart {
    hull: Vec<[f32; 2]>,
    /// Mean distance along the view direction; larger = farther away.
    depth: f32,
    color: Color32,
}

fn project(basis: &ViewBasis, parts: &[BodyPart]) -> Vec<ProjectedPart> {
    let f = basis.forward();
    let mut parts: Vec<ProjectedPart> = parts
        .iter()
        .map(|part| {
            let mut depth = 0.0;
            let flat = part
                .pts
                .iter()
                .map(|&p| {
                    depth += dot3(p, f);
                    basis.screen_dir(p)
                })
                .collect();
            ProjectedPart {
                hull: convex_hull(flat),
                depth: depth / part.pts.len() as f32,
                color: part.color,
            }
        })
        .collect();
    // Painter's algorithm: farthest first. Exact enough for disjoint convex
    // blobs at badge size.
    parts.sort_by(|a, b| {
        b.depth
            .partial_cmp(&a.depth)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    parts
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Side length of the badge, in points.
pub(super) const BADGE_SIZE: f32 = 56.0;
/// Inset from the viewport's bottom-right corner.
const BADGE_INSET: f32 = 6.0;
/// Viewports smaller than this in either dimension don't get a badge — it
/// would crowd the image, and the letters already carry the orientation.
pub(super) const MIN_VIEWPORT_SIDE: f32 = 160.0;

/// Bottom-right badge box for a viewport. That is the only free corner: the
/// viewport name is top-left, the maximize button top-right, and the four
/// anatomical letters sit at the edge midpoints.
pub(super) fn badge_rect(viewport: Rect) -> Rect {
    badge_rect_sized(viewport, BADGE_SIZE)
}

// ---------------------------------------------------------------------------
// Hover magnification
// ---------------------------------------------------------------------------
//
// At 56 pt the figure reads as an orientation cue but not always as a shape —
// an axial view foreshortens it to a blob, and a tinted hand is a couple of
// pixels wide. Resting the pointer on it enlarges it for a few seconds so it
// can actually be inspected, then it returns to its unobtrusive size.

/// How long the pointer must rest on the badge before it grows.
const MAGNIFY_DELAY: f64 = 2.0;
/// How long it stays grown, once it has.
const MAGNIFY_HOLD: f64 = 5.0;
/// Grown side length, as a multiple of [`BADGE_SIZE`].
const MAGNIFY_FACTOR: f32 = 2.0;
/// Grow / shrink tween, in seconds. Short enough not to eat into the hold,
/// long enough that the badge is seen to grow rather than to jump.
const MAGNIFY_TWEEN: f32 = 0.25;

/// Per-badge magnification state, kept in egui temp memory.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct MagnifyState {
    /// When the pointer entered the badge; `None` while it is elsewhere.
    entered: Option<f64>,
    /// When the current enlargement ends; `None` while at rest.
    grown_until: Option<f64>,
    /// This visit has already had its enlargement. Keeps a pointer parked on
    /// the badge from making it pulse every seven seconds — growing again
    /// takes leaving and coming back.
    spent: bool,
}

/// One frame of the magnification state machine. Pure, so the timing is
/// testable without an egui context.
fn magnify_step(mut st: MagnifyState, over: bool, now: f64) -> MagnifyState {
    if over {
        let entered = *st.entered.get_or_insert(now);
        if !st.spent && now - entered >= MAGNIFY_DELAY {
            st.grown_until = Some(now + MAGNIFY_HOLD);
            st.spent = true;
        }
    } else {
        // Leaving does not cut the enlargement short — the hold runs out on
        // its own — but it does re-arm the badge for the next visit.
        st.entered = None;
        st.spent = false;
    }
    if st.grown_until.is_some_and(|t| now >= t) {
        st.grown_until = None;
    }
    st
}

/// The badge box to draw into, grown while the pointer rests on it.
///
/// Painting only, like the badge itself: the rect is read from the pointer
/// position rather than from an `interact`, so a magnified badge still cannot
/// take a click from windowing or a geometry tool.
pub(super) fn hover_badge_rect(painter: &Painter, viewport: Rect) -> Rect {
    let ctx = painter.ctx();
    let base = badge_rect(viewport);
    // The badge's own corner is its identity: one badge per viewport, and two
    // viewports never share a corner.
    let id = egui::Id::unique((
        "orientation_badge_magnify",
        base.max.x.to_bits(),
        base.max.y.to_bits(),
    ));
    let now = ctx.input(|i| i.time);
    let before: MagnifyState = ctx.data_mut(|d| d.get_temp(id)).unwrap_or_default();

    // Hit-test the *drawn* box, not the resting one: once grown, the pointer
    // often sits in the part that only exists while it is grown, and that has
    // to keep counting as hovering it.
    let hit = if before.grown_until.is_some() {
        badge_rect_sized(viewport, BADGE_SIZE * MAGNIFY_FACTOR)
    } else {
        base
    };
    let over = ctx.pointer_hover_pos().is_some_and(|p| hit.contains(p));
    let st = magnify_step(before, over, now);
    ctx.data_mut(|d| d.insert_temp(id, st));

    // A pointer that rests without moving generates no events, so nothing
    // would repaint at the moment the delay or the hold runs out.
    let wake =
        |secs: f64| ctx.request_repaint_after(std::time::Duration::from_secs_f64(secs.max(0.0)));
    if let Some(t) = st.entered.filter(|_| !st.spent) {
        wake(MAGNIFY_DELAY - (now - t));
    }
    if let Some(t) = st.grown_until {
        wake(t - now);
    }

    let f = ctx.animate_bool_with_time(id, st.grown_until.is_some(), MAGNIFY_TWEEN);
    badge_rect_sized(viewport, BADGE_SIZE * (1.0 + f * (MAGNIFY_FACTOR - 1.0)))
}

/// Draw the patient badge for a single image shown in its *own* acquisition
/// plane, in the standard bottom-right corner of `viewport`.
///
/// The facade the radial viewer reads. Same projection the MPR viewports use,
/// so a spoke and a slice of the same patient are drawn by identical code —
/// exactly the reason the mannequin and the edge letters share one basis.
/// `stable_about` names a rotation axis in patient LPS when the caller sweeps
/// the view around it. The badge is then fitted to a cylinder about that axis
/// rather than to the current silhouette. Without it, [`draw_parts`]'s per-view
/// fit recomputes both scale and centre from the projected outline — stable for
/// a fixed MPR viewport, but not for a rotating one: a body is far wider
/// face-on than edge-on, so the figure swells, shrinks and slides through the
/// sweep and reads as tumbling. See the note on [`draw_parts`].
pub fn draw_patient_badge(
    painter: &Painter,
    viewport: Rect,
    iop: [f32; 6],
    patient: &PatientInfo,
    stable_about: Option<[f32; 3]>,
) {
    let basis = ViewBasis::for_plane(Plane::Axial, iop);
    let body = FigureBody::for_patient(patient);
    let rect = hover_badge_rect(painter, viewport);
    match stable_about {
        Some(axis) => {
            let parts = figure_parts(body);
            let fit = cylinder_fit_points(parts, &basis, axis);
            draw_parts(painter, rect, &basis, parts, Some(&fit));
        }
        None => draw(painter, rect, &basis, body),
    }
}

/// Four world points whose projection is the *same box* at every rotation about
/// `axis` — the bounding cylinder of `parts` around it, expressed along the two
/// screen directions of `basis`.
///
/// Exact rather than approximate: in a view that rotates about `axis`, one of
/// the two screen axes is `±axis` and the other stays perpendicular to it, so
/// the two perpendicular points always land on the projected extremes and the
/// two axial points always span the full length.
fn cylinder_fit_points(parts: &[BodyPart], basis: &ViewBasis, axis: [f32; 3]) -> Vec<[f32; 3]> {
    let axis = normalize3(axis);
    let (mut t_min, mut t_max) = (f32::MAX, f32::MIN);
    let mut radius: f32 = 0.0;
    for part in parts {
        for &p in &part.pts {
            let t = dot3(p, axis);
            t_min = t_min.min(t);
            t_max = t_max.max(t);
            let perp = [p[0] - t * axis[0], p[1] - t * axis[1], p[2] - t * axis[2]];
            radius = radius.max(dot3(perp, perp).sqrt());
        }
    }
    if !t_min.is_finite() || !t_max.is_finite() {
        return Vec::new();
    }

    // The screen direction perpendicular to the axis. Whichever screen axis is
    // not the axis itself qualifies; taking the perpendicular component and
    // falling back covers both mountings — the axis running down the image, or
    // across it.
    let perp_component = |v: [f32; 3]| {
        let d = dot3(v, axis);
        normalize3([v[0] - d * axis[0], v[1] - d * axis[1], v[2] - d * axis[2]])
    };
    let mut w = perp_component(basis.s);
    if dot3(w, w) < 0.5 {
        w = perp_component(basis.u);
    }
    if dot3(w, w) < 0.5 {
        return Vec::new();
    }

    let mid = 0.5 * (t_min + t_max);
    let c = [axis[0] * mid, axis[1] * mid, axis[2] * mid];
    vec![
        [axis[0] * t_min, axis[1] * t_min, axis[2] * t_min],
        [axis[0] * t_max, axis[1] * t_max, axis[2] * t_max],
        [
            c[0] + radius * w[0],
            c[1] + radius * w[1],
            c[2] + radius * w[2],
        ],
        [
            c[0] - radius * w[0],
            c[1] - radius * w[1],
            c[2] - radius * w[2],
        ],
    ]
}

/// [`badge_rect`] for a badge of a different side length — the linac room is
/// drawn much larger than the mannequin.
pub(super) fn badge_rect_sized(viewport: Rect, size: f32) -> Rect {
    Rect::from_min_size(
        Pos2::new(
            viewport.max.x - size - BADGE_INSET,
            viewport.max.y - size - BADGE_INSET,
        ),
        egui::Vec2::splat(size),
    )
}

/// Scale a colour's RGB by `f`, keeping its alpha.
///
/// [`Color32`] is premultiplied, so the components are scaled in place and
/// capped at the alpha — that keeps a translucent part (the linac room's beam)
/// a valid colour instead of re-multiplying it a second time.
fn shade(c: Color32, f: f32) -> Color32 {
    let m = |v: u8| ((v as f32 * f).clamp(0.0, 255.0) as u8).min(c.a());
    Color32::from_rgba_premultiplied(m(c.r()), m(c.g()), m(c.b()), c.a())
}

/// The badge's fitted projection: `screen = (ox, oy) + k · basis.screen_dir(p)`.
///
/// Returned by [`draw_parts`] so a caller can put screen-space marks — the
/// linac room's isocenter cross — exactly on top of world points it drew.
#[derive(Clone, Copy, Debug)]
pub(super) struct BadgeFit {
    k: f32,
    ox: f32,
    oy: f32,
}

impl BadgeFit {
    pub(super) fn to_screen(self, basis: &ViewBasis, p: [f32; 3]) -> Pos2 {
        let v = basis.screen_dir(p);
        Pos2::new(self.ox + self.k * v[0], self.oy + self.k * v[1])
    }
}

/// Draws the mannequin into `rect`, seen along `basis`.
///
/// Painted only — no `allocate`, no `Sense` — so the badge can never take a
/// click from windowing or a geometry tool.
pub(super) fn draw(painter: &Painter, rect: Rect, basis: &ViewBasis, body: FigureBody) {
    draw_parts(painter, rect, basis, figure_parts(body), None);
}

/// The renderer behind [`draw`], for any set of convex parts.
///
/// `fit_pts`, when given, replaces the parts' own extent as what gets fitted
/// into `rect`. A scene that moves — the linac room's gantry — needs a fixed
/// reference extent, or every control point rescales the whole picture.
pub(super) fn draw_parts(
    painter: &Painter,
    rect: Rect,
    basis: &ViewBasis,
    parts: &[BodyPart],
    fit_pts: Option<&[[f32; 3]]>,
) -> Option<BadgeFit> {
    let parts = project(basis, parts);
    if parts.is_empty() {
        return None;
    }

    // Fit into the badge. Per-view fit, not a fixed world scale: an axial view
    // foreshortens the figure to roughly a quarter of its coronal extent and a
    // fixed scale would render it unreadably small. The badge is an
    // orientation cue, never a measurement.
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let mut grow = |v: [f32; 2]| {
        x0 = x0.min(v[0]);
        x1 = x1.max(v[0]);
        y0 = y0.min(v[1]);
        y1 = y1.max(v[1]);
    };
    match fit_pts {
        Some(pts) => pts.iter().for_each(|&p| grow(basis.screen_dir(p))),
        None => parts
            .iter()
            .for_each(|p| p.hull.iter().for_each(|&v| grow(v))),
    }
    let pad = rect.width() * 0.07;
    let k = ((rect.width() - 2.0 * pad) / (x1 - x0).max(1e-6))
        .min((rect.height() - 2.0 * pad) / (y1 - y0).max(1e-6));
    if !k.is_finite() || k <= 0.0 {
        return None;
    }
    let ox = rect.center().x - k * (x0 + x1) * 0.5;
    let oy = rect.center().y - k * (y0 + y1) * 0.5;
    let to_screen = |v: [f32; 2]| Pos2::new(ox + k * v[0], oy + k * v[1]);

    let (d_min, d_max) = (
        parts.last().map(|p| p.depth).unwrap_or(0.0),
        parts.first().map(|p| p.depth).unwrap_or(1.0),
    );
    let d_span = (d_max - d_min).max(1e-6);
    let line_w = (rect.width() / 64.0).max(0.8);

    for part in &parts {
        if part.hull.len() < 3 {
            continue;
        }
        let far = ((part.depth - d_min) / d_span).clamp(0.0, 1.0);
        let lit = 1.02 - 0.34 * far;

        let poly: Vec<Pos2> = part.hull.iter().map(|&v| to_screen(v)).collect();
        let (mut bx0, mut by0, mut bx1, mut by1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in &poly {
            bx0 = bx0.min(p.x);
            bx1 = bx1.max(p.x);
            by0 = by0.min(p.y);
            by1 = by1.max(p.y);
        }
        // Fixed light at the screen's upper-left: the gradient runs along the
        // part's bounding-box diagonal, exactly like a two-stop linear
        // gradient from (bx0, by0) to (bx1, by1).
        let (gx, gy) = (bx1 - bx0, by1 - by0);
        let g_len2 = (gx * gx + gy * gy).max(1e-6);
        let tone_at = |p: Pos2| {
            let t = (((p.x - bx0) * gx + (p.y - by0) * gy) / g_len2).clamp(0.0, 1.0);
            shade(part.color, lit * (1.0 - 0.62 * t))
        };

        // `Shape::convex_polygon` takes one flat fill, so the gradient is a
        // triangle fan with per-vertex colours instead. The apex is the mean
        // of the hull vertices, which is always *inside* a convex polygon —
        // the bounding-box centre is not (a thin diagonal limb can put it
        // outside, folding the fan over itself).
        let centroid = poly.iter().fold(Pos2::ZERO, |a, p| a + p.to_vec2()) / poly.len() as f32;
        let mut mesh = Mesh::default();
        mesh.vertices.push(Vertex {
            pos: centroid,
            uv: egui::epaint::WHITE_UV,
            color: tone_at(centroid),
        });
        for &p in &poly {
            mesh.vertices.push(Vertex {
                pos: p,
                uv: egui::epaint::WHITE_UV,
                color: tone_at(p),
            });
        }
        let n = poly.len() as u32;
        for i in 0..n {
            mesh.indices.extend_from_slice(&[0, 1 + i, 1 + (i + 1) % n]);
        }
        painter.add(Shape::mesh(mesh));

        // Premultiplied throughout: fading the outline scales the components
        // and the alpha together.
        let fade = 0.55 - 0.25 * far;
        let dim = |v: u8| (v as f32 * fade) as u8;
        let outline = Color32::from_rgba_premultiplied(
            dim(part.color.r()),
            dim(part.color.g()),
            dim(part.color.b()),
            dim(part.color.a()),
        );
        painter.add(Shape::closed_line(poly, Stroke::new(line_w, outline)));
    }
    Some(BadgeFit { k, ox, oy })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::mpr_viewer::viewport_render::labels::orientation_labels_for_plane;

    const HFS: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    const FFS: [f32; 6] = [-1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    const HFP: [f32; 6] = [-1.0, 0.0, 0.0, 0.0, -1.0, 0.0];
    const FFP: [f32; 6] = [1.0, 0.0, 0.0, 0.0, -1.0, 0.0];
    /// Left-lateral decubitus: columns run anterior, rows run left.
    const DECUB: [f32; 6] = [0.0, -1.0, 0.0, 1.0, 0.0, 0.0];

    /// The rotation axis of a real radial series, and the row cosine of its
    /// first spoke. See `model::radial_series`.
    const RADIAL_AXIS: [f32; 3] = [0.0353062, 0.462368, -0.885985];
    const RADIAL_SPOKE_0: [f32; 3] = [0.999207, 0.0, 0.039818];

    /// Projected bounding box of `pts` under `basis`, as `(x0, y0, x1, y1)` —
    /// exactly what `draw_parts` fits into the badge.
    fn fit_box(basis: &ViewBasis, pts: &[[f32; 3]]) -> (f32, f32, f32, f32) {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for &p in pts {
            let v = basis.screen_dir(p);
            x0 = x0.min(v[0]);
            x1 = x1.max(v[0]);
            y0 = y0.min(v[1]);
            y1 = y1.max(v[1]);
        }
        (x0, y0, x1, y1)
    }

    /// The badge of a rotating view must keep one scale and one centre. The
    /// silhouette's own extent does not — a body is much wider face-on than
    /// edge-on — so a sweep fitted to it makes the mannequin swell, shrink and
    /// slide, which is seen as tumbling.
    #[test]
    fn the_cylinder_fit_is_the_same_box_at_every_sweep_angle() {
        let parts = figure_parts(FigureBody::Male);
        let mut reference: Option<(f32, f32, f32, f32)> = None;
        let mut silhouette_widths: Vec<f32> = Vec::new();

        for k in 0..19 {
            // Spoke k: the row cosine rotated about the axis, column cosine fixed.
            let deg = -(k as f32) * 10.0;
            let (s, c) = deg.to_radians().sin_cos();
            let w = cross3(RADIAL_AXIS, RADIAL_SPOKE_0);
            let r = [
                RADIAL_SPOKE_0[0] * c + w[0] * s,
                RADIAL_SPOKE_0[1] * c + w[1] * s,
                RADIAL_SPOKE_0[2] * c + w[2] * s,
            ];
            let iop = [
                r[0],
                r[1],
                r[2],
                RADIAL_AXIS[0],
                RADIAL_AXIS[1],
                RADIAL_AXIS[2],
            ];
            let basis = ViewBasis::for_plane(Plane::Axial, iop);

            let fit = cylinder_fit_points(parts, &basis, RADIAL_AXIS);
            let got = fit_box(&basis, &fit);
            match reference {
                None => reference = Some(got),
                Some(want) => {
                    for (a, b) in [
                        (got.0, want.0),
                        (got.1, want.1),
                        (got.2, want.2),
                        (got.3, want.3),
                    ] {
                        assert!((a - b).abs() < 1e-4, "spoke {k}: {got:?} vs {want:?}");
                    }
                }
            }

            // The silhouette this replaces really does change, so the test is
            // guarding a live problem rather than restating a tautology.
            let all: Vec<[f32; 3]> = parts.iter().flat_map(|p| p.pts.iter().copied()).collect();
            let b = fit_box(&basis, &all);
            silhouette_widths.push(b.2 - b.0);
        }

        let w_min = silhouette_widths.iter().cloned().fold(f32::MAX, f32::min);
        let w_max = silhouette_widths.iter().cloned().fold(f32::MIN, f32::max);
        assert!(
            w_max > w_min * 1.5,
            "silhouette width barely varies ({w_min}..{w_max}) — the fit test proves nothing"
        );
    }

    const ALL_PLANES: [Plane; 3] = [Plane::Axial, Plane::Coronal, Plane::Sagittal];
    const ALL_IOPS: [(&str, [f32; 6]); 5] = [
        ("HFS", HFS),
        ("FFS", FFS),
        ("HFP", HFP),
        ("FFP", FFP),
        ("DECUB", DECUB),
    ];

    fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
        [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
    }

    /// The built figures, in the default hand-tint convention. The tests below
    /// are about geometry, which no convention changes, so they all read the
    /// same two bodies.
    fn male() -> &'static [BodyPart] {
        figure_parts_with(FigureBody::Male, FigureHandColors::RedRight)
    }

    fn female() -> &'static [BodyPart] {
        figure_parts_with(FigureBody::Female, FigureHandColors::RedRight)
    }

    /// The point of the *built* figure farthest along `axis`. Reading the
    /// extremes back out of the geometry (rather than restating them as
    /// constants) means these tests still hold if the mannequin is reshaped.
    fn extreme(axis: [f32; 3]) -> [f32; 3] {
        male()
            .iter()
            .flat_map(|part| part.pts.iter().copied())
            .max_by(|a, b| {
                dot3(*a, axis)
                    .partial_cmp(&dot3(*b, axis))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .expect("figure has points")
    }

    fn crown() -> [f32; 3] {
        extreme([0.0, 0.0, 1.0])
    }

    fn sole() -> [f32; 3] {
        extreme([0.0, 0.0, -1.0])
    }

    /// The figure's three anatomical axes, each isolated as the difference
    /// between two landmarks so no other axis contributes: patient-Left,
    /// Anterior, Superior.
    fn figure_axes() -> [(&'static str, [f32; 3]); 3] {
        [
            ("L", sub(HAND_LEFT, HAND_RIGHT)),
            ("A", sub(NOSE_TIP, HEAD_CENTER)),
            ("S", sub(crown(), sole())),
        ]
    }

    /// The basis half of the invariant, exactly: the anatomical unit axes must
    /// project toward the edges carrying their letters, and the slice normal
    /// must project to nothing.
    #[test]
    fn view_basis_maps_lps_axes_to_their_edge_labels() {
        const LPS_AXES: [(&str, [f32; 3]); 3] = [
            ("L", [1.0, 0.0, 0.0]),
            ("A", [0.0, -1.0, 0.0]),
            ("S", [0.0, 0.0, 1.0]),
        ];
        for (name, iop) in ALL_IOPS {
            for plane in ALL_PLANES {
                let labels = orientation_labels_for_plane(plane, iop);
                let basis = ViewBasis::for_plane(plane, iop);
                for (letter, axis) in LPS_AXES {
                    let d = basis.screen_dir(axis);
                    let ctx = format!("{name} {plane:?} axis {letter} -> {d:?} labels {labels:?}");
                    match labels.iter().position(|l| *l == letter) {
                        // [top, bottom, left, right]
                        Some(0) => assert!(d[1] < -0.99, "{ctx}: expected up"),
                        Some(1) => assert!(d[1] > 0.99, "{ctx}: expected down"),
                        Some(2) => assert!(d[0] < -0.99, "{ctx}: expected left"),
                        Some(3) => assert!(d[0] > 0.99, "{ctx}: expected right"),
                        Some(_) => unreachable!(),
                        // Letter on no edge: that axis is the slice normal.
                        None => assert!(d[0].abs() + d[1].abs() < 1e-4, "{ctx}: expected normal"),
                    }
                }
            }
        }
    }

    /// The geometry half: each pair of landmarks must actually differ along the
    /// anatomical axis it stands for, so the mannequin's own asymmetry — not
    /// just the basis — carries the orientation.
    #[test]
    fn figure_landmark_axes_follow_their_anatomical_axis() {
        for (letter, axis) in figure_axes() {
            let len = dot3(axis, axis).sqrt();
            let along = match letter {
                "L" => axis[0],
                "A" => -axis[1],
                _ => axis[2],
            };
            assert!(
                along > 0.9 * len,
                "landmark axis {letter} = {axis:?} is not dominated by its anatomical axis"
            );
        }
    }

    /// The two halves joined: a landmark pair whose letter is on an edge must
    /// project toward *that* edge, and one whose letter is out of plane must
    /// collapse to a small residual. This is what makes a mirrored mannequin a
    /// test failure rather than a silent contradiction of a correct letter.
    #[test]
    fn figure_landmarks_project_toward_their_edge_labels() {
        for (name, iop) in ALL_IOPS {
            for plane in ALL_PLANES {
                let labels = orientation_labels_for_plane(plane, iop);
                let basis = ViewBasis::for_plane(plane, iop);
                for (letter, axis) in figure_axes() {
                    let axis_len = dot3(axis, axis).sqrt();
                    let d = basis.screen_dir(axis);
                    let len = (d[0] * d[0] + d[1] * d[1]).sqrt();
                    let ctx = format!("{name} {plane:?} axis {letter} -> {d:?} labels {labels:?}");
                    match labels.iter().position(|l| *l == letter) {
                        Some(0) => assert!(d[1] < -0.5 * len && len > 0.1, "{ctx}: expected up"),
                        Some(1) => assert!(d[1] > 0.5 * len && len > 0.1, "{ctx}: expected down"),
                        Some(2) => assert!(d[0] < -0.5 * len && len > 0.1, "{ctx}: expected left"),
                        Some(3) => assert!(d[0] > 0.5 * len && len > 0.1, "{ctx}: expected right"),
                        Some(_) => unreachable!(),
                        // Out of plane. Not exactly zero: the landmark pairs
                        // are anatomical points, not pure axes (the nose sits
                        // slightly above the head centre, the soles slightly
                        // to one side of the crown), so only the residual is
                        // bounded.
                        None => assert!(len < 0.3 * axis_len, "{ctx}: expected out-of-plane"),
                    }
                }
            }
        }
    }

    /// HFS regression pin, spelled out so the expected picture is readable
    /// without running the projection in your head: axial is seen from the
    /// patient's feet, so the soles are nearest the viewer and the patient's
    /// left hand is on the right of the screen.
    #[test]
    fn hfs_axial_is_viewed_from_the_feet() {
        let basis = ViewBasis::for_plane(Plane::Axial, HFS);
        assert!(basis.screen_dir(sub(HAND_LEFT, HAND_RIGHT))[0] > 0.0);
        assert!(basis.screen_dir(sub(NOSE_TIP, HEAD_CENTER))[1] < 0.0);
        // Into-the-screen is patient-superior: the feet are closest.
        assert!(dot3(sole(), basis.forward()) < dot3(crown(), basis.forward()));
    }

    /// FFS axial is the mirror case: seen from the head, so the letters swap
    /// R/L and the figure turns to face the viewer.
    #[test]
    fn ffs_axial_is_viewed_from_the_head() {
        let basis = ViewBasis::for_plane(Plane::Axial, FFS);
        assert!(basis.screen_dir(sub(HAND_LEFT, HAND_RIGHT))[0] < 0.0);
        assert!(dot3(crown(), basis.forward()) < dot3(sole(), basis.forward()));
    }

    /// The 3D pane's camera basis must agree with the 2D one when the camera
    /// is placed where a coronal viewport looks from (anterior, looking
    /// posterior): patient-left on the right of the screen, superior up.
    #[test]
    fn camera_basis_matches_the_coronal_viewport() {
        let basis = ViewBasis::for_camera([0.0, 0.0, 0.0], [0.0, -500.0, 0.0]);
        let coronal = ViewBasis::for_plane(Plane::Coronal, HFS);
        for i in 0..3 {
            assert!((basis.s[i] - coronal.s[i]).abs() < 1e-5, "s[{i}]");
            assert!((basis.u[i] - coronal.u[i]).abs() < 1e-5, "u[{i}]");
        }
    }

    /// `for_fixed_view` is `for_camera` with the world-up spelled out: given the
    /// same direction and patient `+z`, the two must agree exactly. The linac
    /// room needs the explicit form because its camera looks nearly along `+z`,
    /// where `for_camera`'s lock is degenerate.
    #[test]
    fn fixed_view_reproduces_the_camera_basis_for_z_up() {
        for camera in [
            [300.0, -300.0, 200.0],
            [0.0, -500.0, 0.0],
            [-120.0, 40.0, -90.0],
        ] {
            let target = [10.0, -5.0, 20.0];
            let by_camera = ViewBasis::for_camera(target, camera);
            let dir = [
                target[0] - camera[0],
                target[1] - camera[1],
                target[2] - camera[2],
            ];
            let fixed = ViewBasis::for_fixed_view(dir, [0.0, 0.0, 1.0]);
            for i in 0..3 {
                assert!((fixed.s[i] - by_camera.s[i]).abs() < 1e-6, "s[{i}]");
                assert!((fixed.u[i] - by_camera.u[i]).abs() < 1e-6, "u[{i}]");
            }
        }
    }

    #[test]
    fn the_hands_are_mirror_images() {
        assert_eq!(mirror_x(&[HAND_RIGHT])[0], HAND_LEFT);
    }

    // ── Hand-tint convention ────────────────────────────────────────────────

    /// Mean x (patient-left positive) of the part painted `tint`.
    fn tinted_side(parts: &'static [BodyPart], tint: Color32) -> f32 {
        let part = parts
            .iter()
            .find(|p| p.color == tint)
            .expect("a hand carries this tint");
        part.pts.iter().map(|p| p[0]).sum::<f32>() / part.pts.len() as f32
    }

    /// The setting is a colour swap and nothing else: same parts, same points,
    /// every other colour untouched. If it ever moved geometry it would change
    /// what the badge *says*, which is the one thing it must not do.
    #[test]
    fn the_hand_convention_swaps_only_the_two_hand_tints() {
        for body in [FigureBody::Male, FigureBody::Female] {
            let red_right = figure_parts_with(body, FigureHandColors::RedRight);
            let red_left = figure_parts_with(body, FigureHandColors::RedLeft);
            assert_eq!(red_right.len(), red_left.len(), "{body:?}");
            for (a, b) in red_right.iter().zip(red_left) {
                assert_eq!(a.pts, b.pts, "{body:?}: geometry moved");
                let want = match a.color {
                    HAND_RED => HAND_GREEN,
                    HAND_GREEN => HAND_RED,
                    other => other,
                };
                assert_eq!(b.color, want, "{body:?}: unexpected recolour");
            }

            // ... and the swap is the one the names promise: red sits on the
            // patient's right (−x) by default, on the left (+x) nautically.
            assert!(tinted_side(red_right, HAND_RED) < 0.0, "{body:?}");
            assert!(tinted_side(red_right, HAND_GREEN) > 0.0, "{body:?}");
            assert!(tinted_side(red_left, HAND_RED) > 0.0, "{body:?}");
            assert!(tinted_side(red_left, HAND_GREEN) < 0.0, "{body:?}");
        }
    }

    #[test]
    fn the_hand_convention_defaults_to_red_right_and_follows_the_setting() {
        assert_eq!(hand_colors(), FigureHandColors::RedRight);
        set_hand_colors(FigureHandColors::RedLeft);
        assert_eq!(hand_colors(), FigureHandColors::RedLeft);
        // Leave the process as the rest of the suite found it.
        set_hand_colors(FigureHandColors::RedRight);
    }

    // ── Female figure ───────────────────────────────────────────────────────

    fn patient(id: &str, sex: &str) -> PatientInfo {
        PatientInfo {
            name: format!("Patient^{id}"),
            id: id.to_owned(),
            birth_date: "19700101".to_owned(),
            sex: sex.to_owned(),
        }
    }

    #[test]
    fn a_stated_sex_picks_the_body() {
        for sex in ["F", "f", " F "] {
            assert_eq!(
                FigureBody::for_patient(&patient("1", sex)),
                FigureBody::Female,
                "{sex:?}"
            );
        }
        for sex in ["M", "m", " M "] {
            assert_eq!(
                FigureBody::for_patient(&patient("1", sex)),
                FigureBody::Male,
                "{sex:?}"
            );
        }
    }

    /// The anti-flicker property, and the reason the flip is keyed rather than
    /// drawn fresh: the badge is repainted every frame in three panes at once,
    /// and they must all land on the same body.
    #[test]
    fn an_unstated_sex_flips_a_coin_that_stays_flipped() {
        for sex in ["O", "o", "", "   ", "?", "Female"] {
            let p = patient("42", sex);
            let first = FigureBody::for_patient(&p);
            for _ in 0..100 {
                assert_eq!(FigureBody::for_patient(&p), first, "{sex:?} changed");
            }
            // A patient is one patient however the record is spelled: the same
            // identity always lands the same way.
            assert_eq!(FigureBody::for_patient(&patient("42", sex)), first);
        }
    }

    /// ... but it is a *coin*: across patients both bodies come up. With 200
    /// distinct keys, all-heads has probability 2⁻¹⁹⁹.
    #[test]
    fn the_coin_is_not_a_constant() {
        let bodies: Vec<FigureBody> = (0..200)
            .map(|i| FigureBody::for_patient(&patient(&format!("p{i}"), "O")))
            .collect();
        assert!(bodies.contains(&FigureBody::Male));
        assert!(bodies.contains(&FigureBody::Female));
    }

    /// The female figure is the male one plus exactly two parts, so nothing
    /// about the shared body — and none of the handedness landmarks — can drift
    /// between them.
    #[test]
    fn the_female_figure_adds_two_domes_to_the_same_body() {
        let male = figure_parts(FigureBody::Male);
        let female = figure_parts(FigureBody::Female);
        assert_eq!(female.len(), male.len() + 2);

        let (added, shared): (Vec<_>, Vec<_>) = female
            .iter()
            .partition(|p| !male.iter().any(|m| m.pts == p.pts));
        assert_eq!(added.len(), 2);
        assert_eq!(shared.len(), male.len());

        for dome in &added {
            // On the chest, and mirrored across the midline.
            let cx = dome.pts.iter().map(|p| p[0]).sum::<f32>() / dome.pts.len() as f32;
            assert!(cx.abs() > 0.04, "dome sits on the midline: {cx}");
            // Mirrored to within float noise: the two domes are built from
            // the same sample angles about opposite centres, not by mirroring
            // one into the other, so the points differ in the last bits.
            let mirrored = mirror_x(&dome.pts);
            assert!(
                added.iter().any(|o| mirrored.iter().all(|m| o
                    .pts
                    .iter()
                    .any(|p| (0..3).all(|i| (p[i] - m[i]).abs() < 1e-5)))),
                "the domes are not mirror images"
            );
            // A dome, not a sphere: flat at the back, bulging anterior (−y).
            let back = dome.pts.iter().fold(f32::MIN, |a, p| a.max(p[1]));
            let front = dome.pts.iter().fold(f32::MAX, |a, p| a.min(p[1]));
            assert!((back - BREAST_CENTER[1]).abs() < 1e-6, "back is not flat");
            assert!(front < back, "dome does not bulge anterior");
        }
    }

    /// The chest is a silhouette cue, never a landmark, so it stays behind the
    /// nose — which is what actually carries the A-P direction, and is drawn in
    /// its own colour to say so. (The toes reach further forward than either;
    /// they are not a cue anyone reads for anterior.)
    #[test]
    fn the_breasts_stay_behind_the_nose() {
        let male_front = male()
            .iter()
            .flat_map(|p| p.pts.iter())
            .fold(f32::MAX, |a, p| a.min(p[1]));
        let female_front = female()
            .iter()
            .flat_map(|p| p.pts.iter())
            .fold(f32::MAX, |a, p| a.min(p[1]));
        assert_eq!(
            female_front, male_front,
            "the domes changed how far forward the figure reaches"
        );
        let dome_front = BREAST_CENTER[1] - BREAST_RADII[1];
        assert!(
            dome_front > NOSE_TIP[1],
            "the chest reaches {dome_front}, in front of the nose at {}",
            NOSE_TIP[1]
        );
        // ... and it does stand proud of the chest wall, or it would be
        // invisible: the torso's anterior face at chest level is −0.118.
        assert!(dome_front < -0.13, "the domes do not clear the chest wall");
    }

    /// Both bodies keep the plan-25 handedness: the domes are symmetric, so
    /// they must not disturb what the tinted landmarks say.
    #[test]
    fn both_bodies_project_their_landmarks_the_same_way() {
        for plane in ALL_PLANES {
            let basis = ViewBasis::for_plane(plane, HFS);
            for (letter, axis) in figure_axes() {
                let d = basis.screen_dir(axis);
                assert!(d[0].is_finite() && d[1].is_finite(), "{plane:?} {letter}");
            }
            // The female figure's extra parts are mirror-symmetric, so its
            // silhouette is still asymmetric only where the body is.
            let left = female()
                .iter()
                .flat_map(|p| p.pts.iter())
                .fold(f32::MIN, |a, p| a.max(p[0]));
            let right = female()
                .iter()
                .flat_map(|p| p.pts.iter())
                .fold(f32::MAX, |a, p| a.min(p[0]));
            assert!((left + right).abs() < 1e-3, "figure is off-centre");
        }
    }

    #[test]
    fn figure_is_asymmetric_in_all_three_axes() {
        // A symmetric mannequin would hide the very bug the tests exist for.
        for (label, axis) in figure_axes() {
            let len = axis.iter().map(|v| v * v).sum::<f32>().sqrt();
            assert!(len > 0.1, "axis {label} is degenerate");
        }
    }

    #[test]
    fn convex_hull_wraps_a_square_and_drops_interior_points() {
        let hull = convex_hull(vec![
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, 1.0],
            [0.0, 1.0],
            [0.5, 0.5],
        ]);
        assert_eq!(hull.len(), 4, "interior point must be dropped: {hull:?}");
    }

    #[test]
    fn every_part_projects_to_a_fillable_hull() {
        for plane in ALL_PLANES {
            for body in [FigureBody::Male, FigureBody::Female] {
                let parts = project(&ViewBasis::for_plane(plane, HFS), figure_parts(body));
                assert_eq!(parts.len(), figure_parts(body).len());
                for p in &parts {
                    assert!(p.hull.len() >= 3, "{plane:?} {body:?}: degenerate hull");
                }
            }
        }
    }

    #[test]
    fn parts_are_sorted_far_to_near() {
        let parts = project(
            &ViewBasis::for_camera([0.0, 0.0, 0.0], [300.0, -300.0, 200.0]),
            figure_parts(FigureBody::Male),
        );
        for w in parts.windows(2) {
            assert!(w[0].depth >= w[1].depth);
        }
    }

    /// Runs the magnification state machine over a hover pattern sampled every
    /// 0.25 s and returns whether the badge is grown at each sample.
    fn magnify_trace(hover: &[bool]) -> Vec<bool> {
        let mut st = MagnifyState::default();
        hover
            .iter()
            .enumerate()
            .map(|(i, &over)| {
                st = magnify_step(st, over, i as f64 * 0.25);
                st.grown_until.is_some()
            })
            .collect()
    }

    #[test]
    fn magnify_needs_a_sustained_hover() {
        // Two seconds of hovering, then it grows; a brush past does nothing.
        let trace = magnify_trace(&[true; 12]);
        assert!(!trace[7], "grown before the 2 s delay (t = 1.75 s)");
        assert!(trace[8], "not grown at the 2 s delay");
        assert!(
            magnify_trace(&[true, true, true, false, false])
                .iter()
                .all(|&g| !g)
        );
    }

    #[test]
    fn magnify_holds_five_seconds_then_shrinks() {
        // Grows at t = 2 s, so the hold runs to t = 7 s.
        let trace = magnify_trace(&[true; 32]);
        assert!(trace[27], "shrank before the 5 s hold was up (t = 6.75 s)");
        assert!(!trace[28], "still grown after the 5 s hold (t = 7 s)");
    }

    #[test]
    fn magnify_does_not_pulse_while_parked() {
        // A pointer left on the badge for half a minute grows it exactly once.
        let trace = magnify_trace(&[true; 120]);
        let starts = trace.windows(2).filter(|w| !w[0] && w[1]).count();
        assert_eq!(starts + usize::from(trace[0]), 1, "badge pulsed");
    }

    #[test]
    fn magnify_re_arms_after_leaving() {
        // Grow, let the hold expire, leave, come back: it grows a second time.
        let mut hover = vec![true; 32];
        hover.extend([false; 4]);
        hover.extend([true; 12]);
        let trace = magnify_trace(&hover);
        assert!(!trace[35], "grown while the pointer was away");
        assert!(trace[44], "did not grow again after re-entering");
    }

    #[test]
    fn magnify_hold_survives_the_pointer_leaving() {
        // Leaving mid-hold does not cut the enlargement short.
        let mut hover = vec![true; 10];
        hover.extend([false; 8]);
        let trace = magnify_trace(&hover);
        assert!(trace[8], "not grown at the 2 s delay");
        assert!(trace[17], "shrank the moment the pointer left");
    }
}
