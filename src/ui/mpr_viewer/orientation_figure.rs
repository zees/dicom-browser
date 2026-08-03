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
//! Three landmarks carry a fixed tint (nose blue, left hand green, right hand
//! red). The tint is a second channel on top of position, never a replacement
//! for it, and the tinted points are exactly the ones the handedness tests
//! assert on.

use std::sync::LazyLock;

use egui::{Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, epaint::Vertex};

use super::geometry::{cross3, dot3, normalize3};
use super::types::Plane;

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

    /// Basis of a beam's-eye view, from the **pre-collimation** beam-frame axes
    /// (`right_beam` / `up_beam` of `bev::BevProjection`).
    ///
    /// Those axes are built exactly the way [`Self::for_camera`] builds its
    /// own, with the beam direction (source → isocenter) as forward, so the
    /// figure ends up seen from the source looking along the beam — and, being
    /// the same axes the beam-plane anatomy is sampled with, it describes the
    /// image behind it whatever the beam frame's own assumptions are.
    pub(super) fn for_beam(right: [f32; 3], up: [f32; 3]) -> Self {
        Self {
            s: normalize3(right),
            u: normalize3(up),
        }
    }

    /// Screen-space direction of a patient-space vector, in viewport pixels'
    /// sense (x right, y **down**).
    fn screen_dir(&self, v: [f32; 3]) -> [f32; 2] {
        [dot3(v, self.s), -dot3(v, self.u)]
    }

    /// Into-the-screen direction; larger `dot` = farther from the viewer.
    fn forward(&self) -> [f32; 3] {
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

const BODY_COLOR: Color32 = Color32::from_rgb(226, 218, 200);
const NOSE_COLOR: Color32 = Color32::from_rgb(96, 156, 255);
const HAND_LEFT_COLOR: Color32 = Color32::from_rgb(72, 214, 126);
const HAND_RIGHT_COLOR: Color32 = Color32::from_rgb(246, 96, 82);

struct BodyPart {
    pts: Vec<[f32; 3]>,
    color: Color32,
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

fn mirror_x(pts: &[[f32; 3]]) -> Vec<[f32; 3]> {
    pts.iter().map(|p| [-p[0], p[1], p[2]]).collect()
}

static FIGURE: LazyLock<Vec<BodyPart>> = LazyLock::new(build_figure);

fn build_figure() -> Vec<BodyPart> {
    // Torso: one convex hull through four cross-sections (shoulders, chest,
    // waist, hips).
    let mut torso = Vec::with_capacity(16);
    for (z, hx, hy) in [
        (0.645, 0.215, 0.100),
        (0.450, 0.200, 0.118),
        (0.245, 0.150, 0.098),
        (0.020, 0.172, 0.104),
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
    for (i, pts) in right_side.iter().enumerate() {
        // The hands are built from the landmark constants directly rather than
        // by mirroring, so the tinted parts *are* the points the handedness
        // tests assert on.
        let (left_pts, left_color, right_color) = if i == HAND {
            (
                cuboid(HAND_LEFT, HAND_HALF),
                HAND_LEFT_COLOR,
                HAND_RIGHT_COLOR,
            )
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

fn project(basis: &ViewBasis) -> Vec<ProjectedPart> {
    let f = basis.forward();
    let mut parts: Vec<ProjectedPart> = FIGURE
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
    Rect::from_min_size(
        Pos2::new(
            viewport.max.x - BADGE_SIZE - BADGE_INSET,
            viewport.max.y - BADGE_SIZE - BADGE_INSET,
        ),
        egui::Vec2::splat(BADGE_SIZE),
    )
}

/// Scale a colour's RGB by `f`, keeping alpha opaque.
fn shade(c: Color32, f: f32) -> Color32 {
    let m = |v: u8| (v as f32 * f).clamp(0.0, 255.0) as u8;
    Color32::from_rgb(m(c.r()), m(c.g()), m(c.b()))
}

/// Draws the figure into `rect`, seen along `basis`.
///
/// Painted only — no `allocate`, no `Sense` — so the badge can never take a
/// click from windowing or a geometry tool.
pub(super) fn draw(painter: &Painter, rect: Rect, basis: &ViewBasis) {
    let parts = project(basis);
    if parts.is_empty() {
        return;
    }

    // Fit the whole projected figure into the badge. Per-view fit, not a fixed
    // world scale: an axial view foreshortens the figure to roughly a quarter
    // of its coronal extent and a fixed scale would render it unreadably
    // small. The badge is an orientation cue, never a measurement.
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in &parts {
        for v in &p.hull {
            x0 = x0.min(v[0]);
            x1 = x1.max(v[0]);
            y0 = y0.min(v[1]);
            y1 = y1.max(v[1]);
        }
    }
    let pad = rect.width() * 0.07;
    let k = ((rect.width() - 2.0 * pad) / (x1 - x0).max(1e-6))
        .min((rect.height() - 2.0 * pad) / (y1 - y0).max(1e-6));
    if !k.is_finite() || k <= 0.0 {
        return;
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

        let outline = Color32::from_rgba_unmultiplied(
            part.color.r(),
            part.color.g(),
            part.color.b(),
            ((0.55 - 0.25 * far) * 255.0) as u8,
        );
        painter.add(Shape::closed_line(poly, Stroke::new(line_w, outline)));
    }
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

    /// The point of the *built* figure farthest along `axis`. Reading the
    /// extremes back out of the geometry (rather than restating them as
    /// constants) means these tests still hold if the mannequin is reshaped.
    fn extreme(axis: [f32; 3]) -> [f32; 3] {
        FIGURE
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

    /// A gantry-0 / couch-0 beam travels anterior → posterior, so its
    /// beam's-eye view must look like the coronal viewport: the patient faces
    /// the source, patient-left on the right of the screen, superior up. These
    /// are the axes `bev::beam_frame_axes` produces for `beam_direction(0, 0)`.
    #[test]
    fn beam_basis_for_an_ap_beam_matches_the_coronal_viewport() {
        let basis = ViewBasis::for_beam([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
        let coronal = ViewBasis::for_plane(Plane::Coronal, HFS);
        for i in 0..3 {
            assert!((basis.s[i] - coronal.s[i]).abs() < 1e-5, "s[{i}]");
            assert!((basis.u[i] - coronal.u[i]).abs() < 1e-5, "u[{i}]");
        }
        // Into the screen is the beam direction: the patient's front is nearest
        // the source.
        assert!(dot3(NOSE_TIP, basis.forward()) < dot3(HEAD_CENTER, basis.forward()));
    }

    #[test]
    fn the_hands_are_mirror_images() {
        assert_eq!(mirror_x(&[HAND_RIGHT])[0], HAND_LEFT);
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
            let parts = project(&ViewBasis::for_plane(plane, HFS));
            assert_eq!(parts.len(), FIGURE.len());
            for p in &parts {
                assert!(p.hull.len() >= 3, "{plane:?}: degenerate hull");
            }
        }
    }

    #[test]
    fn parts_are_sorted_far_to_near() {
        let parts = project(&ViewBasis::for_camera(
            [0.0, 0.0, 0.0],
            [300.0, -300.0, 200.0],
        ));
        for w in parts.windows(2) {
            assert!(w[0].depth >= w[1].depth);
        }
    }
}
