use egui::{Color32, Painter, Pos2, Rect, RichText, Stroke, Vec2};

use super::super::orientation_figure::ViewBasis;
use super::super::types::{MaximizedQuadrant, Plane};

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

/// Pick the anatomical label (R/L/A/P/S/I) for a unit-ish patient-LPS
/// direction vector by taking the axis with the largest absolute component.
fn anatomical_label_for_direction(dir: [f32; 3]) -> &'static str {
    let abs = [dir[0].abs(), dir[1].abs(), dir[2].abs()];
    let max_axis = if abs[0] >= abs[1] && abs[0] >= abs[2] {
        0
    } else if abs[1] >= abs[2] {
        1
    } else {
        2
    };
    let positive = dir[max_axis] >= 0.0;
    match max_axis {
        0 if positive => "L", // +X = patient's Left (DICOM LPS)
        0 => "R",
        1 if positive => "P", // +Y = Posterior
        1 => "A",
        _ if positive => "S", // +Z = Superior
        _ => "I",
    }
}

/// Returns the anatomical labels for the four edges of an MPR viewport,
/// derived from the patient orientation in the DICOM dataset (IOP). Order is
/// `[top, bottom, left, right]`. Accounts for the v-flip applied to coronal
/// and sagittal viewports (folded into [`ViewBasis::for_plane`]).
///
/// The letters and the orientation figure read the *same* basis, so the two
/// cannot drift apart — an orientation bug moves both together instead of
/// letting one silently contradict the other.
pub(in crate::ui::mpr_viewer) fn orientation_labels_for_plane(
    plane: Plane,
    iop: [f32; 6],
) -> [&'static str; 4] {
    let basis = ViewBasis::for_plane(plane, iop);
    let up_dir = basis.u;
    let right_dir = basis.s;
    let down_dir = [-up_dir[0], -up_dir[1], -up_dir[2]];
    let left_dir = [-right_dir[0], -right_dir[1], -right_dir[2]];

    [
        anatomical_label_for_direction(up_dir),
        anatomical_label_for_direction(down_dir),
        anatomical_label_for_direction(left_dir),
        anatomical_label_for_direction(right_dir),
    ]
}

/// The four edge letters of an image shown in its *own* acquisition plane,
/// `[top, bottom, left, right]`.
///
/// The facade the radial viewer reads: it shows one acquired image at a time,
/// each with its own orientation, so it needs exactly this and none of the
/// grid-axis machinery around it.
pub fn anatomical_edge_labels(iop: [f32; 6]) -> [&'static str; 4] {
    orientation_labels_for_plane(Plane::Axial, iop)
}

// ---------------------------------------------------------------------------
// Plane naming
// ---------------------------------------------------------------------------

/// One of the three cardinal patient planes — what a viewport is *named* for.
///
/// Distinct from [`Plane`], which names a voxel-grid axis: the two coincide only
/// for a head-first-supine transversal acquisition.
///
/// The plane perpendicular to the patient's long axis is called **transversal**
/// throughout the UI — DICOM's own term is `TRANSVERSE` (Image Orientation, and
/// the retired Patient Orientation values), and it is what this viewer's users
/// say. "Axial" survives only in the code, where [`Plane::Axial`] is a grid-axis
/// identity that other things key off.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::ui::mpr_viewer) enum AnatomicalPlane {
    Transversal,
    Coronal,
    Sagittal,
}

impl AnatomicalPlane {
    fn name(self) -> &'static str {
        match self {
            Self::Transversal => "Transversal",
            Self::Coronal => "Coronal",
            Self::Sagittal => "Sagittal",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Self::Transversal => "Tra",
            Self::Coronal => "Cor",
            Self::Sagittal => "Sag",
        }
    }

    /// The two anatomical letters that lie *along* this plane's normal — the
    /// pair that therefore never appears on the viewport's edges.
    #[cfg(test)]
    fn out_of_plane_letters(self) -> [&'static str; 2] {
        match self {
            Self::Transversal => ["S", "I"],
            Self::Coronal => ["A", "P"],
            Self::Sagittal => ["R", "L"],
        }
    }
}

/// Where a viewport's plane sits relative to the cardinal patient planes:
/// the nearest one, how far off it is, and the runner-up (which carries the
/// rest of the tilt once it is too large for a single name to be honest).
#[derive(Clone, Copy, Debug)]
pub(in crate::ui::mpr_viewer) struct PlaneOrientation {
    pub(in crate::ui::mpr_viewer) nearest: AnatomicalPlane,
    pub(in crate::ui::mpr_viewer) second: AnatomicalPlane,
    pub(in crate::ui::mpr_viewer) tilt_deg: f32,
    /// Into-the-screen direction in patient LPS = ± the plane's normal.
    pub(in crate::ui::mpr_viewer) normal: [f32; 3],
}

/// Below this the tilt is float noise in the direction cosines, not a real
/// obliquity — a 3° gantry tilt is worth showing, a 0.02° rounding error is not.
const TILT_EPS_DEG: f32 = 1.0;
/// Above this no single plane name is honest, so both contributing axes are
/// named. The largest possible tilt is 54.7° (the fully diagonal plane).
pub(in crate::ui::mpr_viewer) const TILT_OBLIQUE_DEG: f32 = 30.0;

/// Classify what a viewport actually shows, from the same [`ViewBasis`] the
/// mannequin badge and the edge letters read.
pub(in crate::ui::mpr_viewer) fn classify_plane(plane: Plane, iop: [f32; 6]) -> PlaneOrientation {
    let normal = ViewBasis::for_plane(plane, iop).forward();
    // Fixed probe order, compared strictly, so an exactly diagonal plane always
    // lands on the same name instead of flipping with float noise.
    let probes = [
        (AnatomicalPlane::Transversal, normal[2].abs()),
        (AnatomicalPlane::Coronal, normal[1].abs()),
        (AnatomicalPlane::Sagittal, normal[0].abs()),
    ];
    let mut sorted = probes;
    sorted.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let (nearest, cos) = sorted[0];
    PlaneOrientation {
        nearest,
        second: sorted[1].0,
        tilt_deg: cos.clamp(0.0, 1.0).acos().to_degrees(),
        normal,
    }
}

/// The corner label of a viewport, in a long and a compact spelling, plus the
/// hover detail.
pub(in crate::ui::mpr_viewer) struct PlaneTitle {
    pub(in crate::ui::mpr_viewer) full: String,
    pub(in crate::ui::mpr_viewer) short: String,
    pub(in crate::ui::mpr_viewer) detail: String,
}

/// Which grid axis a viewport reformats along — the half of the story the
/// anatomical name does not carry.
fn grid_axis_description(plane: Plane) -> &'static str {
    match plane {
        Plane::Axial => "the acquisition plane (along the slice normal)",
        Plane::Coronal => "a reformat along the image rows",
        Plane::Sagittal => "a reformat along the image columns",
    }
}

/// Name a viewport's plane from the patient orientation.
///
/// `None` IOP falls back to the grid name unadorned: with no orientation the
/// anatomy is a guess, and a corner label is read pre-attentively and trusted —
/// the same reason the badge and the edge letters are not drawn at all.
pub(in crate::ui::mpr_viewer) fn plane_title(plane: Plane, iop: Option<[f32; 6]>) -> PlaneTitle {
    let Some(iop) = iop else {
        let grid_name = match plane {
            Plane::Axial => AnatomicalPlane::Transversal,
            Plane::Coronal => AnatomicalPlane::Coronal,
            Plane::Sagittal => AnatomicalPlane::Sagittal,
        };
        return PlaneTitle {
            full: grid_name.name().to_owned(),
            short: grid_name.short().to_owned(),
            detail: format!(
                "Patient orientation unknown — named for the volume's grid axis: {}.",
                grid_axis_description(plane)
            ),
        };
    };

    let o = classify_plane(plane, iop);
    let (full, short) = if o.tilt_deg < TILT_EPS_DEG {
        (o.nearest.name().to_owned(), o.nearest.short().to_owned())
    } else if o.tilt_deg <= TILT_OBLIQUE_DEG {
        (
            format!("{} ({:.0}° oblique)", o.nearest.name(), o.tilt_deg),
            format!("{} {:.0}°", o.nearest.short(), o.tilt_deg),
        )
    } else {
        (
            format!(
                "Oblique ({}/{}, {:.0}°)",
                o.nearest.name(),
                o.second.name(),
                o.tilt_deg
            ),
            format!("Obl {}/{}", o.nearest.short(), o.second.short()),
        )
    };

    let tilt = if o.tilt_deg < TILT_EPS_DEG {
        format!("{}, in the patient's own plane", o.nearest.name())
    } else {
        format!("{}, tilted {:.1}°", o.nearest.name(), o.tilt_deg)
    };
    let detail = format!(
        "{tilt}\n{}\nSlice normal (LPS): ({:.2}, {:.2}, {:.2})",
        grid_axis_description(plane),
        o.normal[0],
        o.normal[1],
        o.normal[2],
    );

    PlaneTitle {
        full,
        short,
        detail,
    }
}

/// Draw a dashed line between `a` and `b` using fixed dash/gap lengths.
pub(super) fn draw_dashed_line(painter: &Painter, a: Pos2, b: Pos2, stroke: Stroke) {
    let delta = b - a;
    let len = delta.length();
    if len < 1.0 {
        return;
    }
    let dir = delta / len;
    const DASH: f32 = 5.0;
    const GAP: f32 = 3.0;
    let mut t = 0.0_f32;
    while t < len {
        let t1 = (t + DASH).min(len);
        painter.line_segment([a + dir * t, a + dir * t1], stroke);
        t += DASH + GAP;
    }
}

/// Draw the small maximize/restore button at the top-right of `viewport_rect`.
/// Returns the new value for `MprViewer::maximized_quadrant` when clicked, or
/// `None` if nothing changed.
pub(super) fn render_viewport_maximize_button(
    ui: &mut egui::Ui,
    viewport_rect: Rect,
    this_quadrant: MaximizedQuadrant,
    current: Option<MaximizedQuadrant>,
) -> Option<Option<MaximizedQuadrant>> {
    const BTN_SIZE: f32 = 22.0;
    const BTN_PAD: f32 = 6.0;
    let btn_rect = Rect::from_min_size(
        Pos2::new(
            viewport_rect.max.x - BTN_SIZE - BTN_PAD,
            viewport_rect.min.y + BTN_PAD,
        ),
        Vec2::splat(BTN_SIZE),
    );
    let am_maximized = current == Some(this_quadrant);
    let (label, tooltip) = if am_maximized {
        ("⊟", "Restore the four-quadrant layout")
    } else {
        ("⛶", "Maximize this view to cover all four viewports")
    };
    let button = egui::Button::new(
        RichText::new(label)
            .size(14.0)
            .color(Color32::from_rgb(240, 240, 240)),
    )
    .fill(Color32::from_rgb(36, 36, 36))
    .stroke(Stroke::new(1.0, Color32::from_gray(96)));
    let response = ui.put(btn_rect, button);
    let clicked = response.clicked();
    let hovered = response.hovered();
    response.on_hover_text(tooltip);
    if clicked || hovered {
        log::debug!(
            "[layout] viewport button @ {:?}: hovered={hovered} clicked={clicked}",
            this_quadrant
        );
    }
    if clicked {
        Some(if am_maximized {
            None
        } else {
            Some(this_quadrant)
        })
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const HFS: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    const FFS: [f32; 6] = [-1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    const HFP: [f32; 6] = [-1.0, 0.0, 0.0, 0.0, -1.0, 0.0];
    const FFP: [f32; 6] = [1.0, 0.0, 0.0, 0.0, -1.0, 0.0];
    /// Left-lateral decubitus: columns run anterior, rows run left.
    const DECUB: [f32; 6] = [0.0, -1.0, 0.0, 1.0, 0.0, 0.0];
    /// Sagittal acquisition: columns run posterior, rows run inferior.
    const SAG: [f32; 6] = [0.0, 1.0, 0.0, 0.0, 0.0, -1.0];

    const ALL_PLANES: [Plane; 3] = [Plane::Axial, Plane::Coronal, Plane::Sagittal];

    /// Gantry tilted by `deg` about the patient's x axis: the rows leave the
    /// axial plane, the columns stay in it.
    fn tilted_gantry(deg: f32) -> [f32; 6] {
        let (s, c) = deg.to_radians().sin_cos();
        [1.0, 0.0, 0.0, 0.0, c, -s]
    }

    fn all_iops() -> Vec<(&'static str, [f32; 6])> {
        vec![
            ("HFS", HFS),
            ("FFS", FFS),
            ("HFP", HFP),
            ("FFP", FFP),
            ("DECUB", DECUB),
            ("SAG", SAG),
            ("TILT20", tilted_gantry(20.0)),
        ]
    }

    /// The invariant that ties the corner label to the edge letters: a viewport
    /// is named for the anatomical axis that has **no** edge letter. The letters
    /// carry the two in-plane axes; the title carries the third.
    #[test]
    fn the_title_names_the_axis_with_no_edge_letter() {
        for (name, iop) in all_iops() {
            for plane in ALL_PLANES {
                let o = classify_plane(plane, iop);
                // Only meaningful while one name still dominates; past that the
                // label itself says "Oblique" and names two axes.
                assert!(
                    o.tilt_deg <= TILT_OBLIQUE_DEG,
                    "{name} {plane:?}: unexpectedly oblique ({:.1}°)",
                    o.tilt_deg
                );
                let letters = orientation_labels_for_plane(plane, iop);
                let ctx = format!("{name} {plane:?} -> {:?} letters {letters:?}", o.nearest);
                for out in o.nearest.out_of_plane_letters() {
                    assert!(!letters.contains(&out), "{ctx}: {out} must not be an edge");
                }
                for other in [
                    AnatomicalPlane::Transversal,
                    AnatomicalPlane::Coronal,
                    AnatomicalPlane::Sagittal,
                ] {
                    if other == o.nearest {
                        continue;
                    }
                    for letter in other.out_of_plane_letters() {
                        assert!(letters.contains(&letter), "{ctx}: {letter} must be an edge");
                    }
                }
            }
        }
    }

    /// The "changed nothing for ordinary data" pin: a cardinal acquisition gets
    /// the bare name, with no tilt annotation anywhere — abbreviated only when
    /// the viewport is too narrow for the full word.
    #[test]
    fn cardinal_orientations_are_named_without_a_tilt() {
        for (name, iop) in [("HFS", HFS), ("FFS", FFS), ("HFP", HFP), ("FFP", FFP)] {
            for (plane, expected, expected_short) in [
                (Plane::Axial, "Transversal", "Tra"),
                (Plane::Coronal, "Coronal", "Cor"),
                (Plane::Sagittal, "Sagittal", "Sag"),
            ] {
                let title = plane_title(plane, Some(iop));
                assert_eq!(title.full, expected, "{name} {plane:?}");
                assert_eq!(title.short, expected_short, "{name} {plane:?}");
            }
        }
    }

    /// A sagittal scan renames every viewport: the native plane *is* sagittal,
    /// and the two reformats swap round.
    #[test]
    fn a_sagittal_acquisition_relabels_all_three_viewports() {
        for (plane, expected) in [
            (Plane::Axial, "Sagittal"),
            (Plane::Coronal, "Transversal"),
            (Plane::Sagittal, "Coronal"),
        ] {
            assert_eq!(plane_title(plane, Some(SAG)).full, expected, "{plane:?}");
        }
    }

    /// Decubitus leaves the acquisition plane transversal but swaps which reformat is
    /// coronal and which sagittal.
    #[test]
    fn decubitus_swaps_the_two_reformats() {
        for (plane, expected) in [
            (Plane::Axial, "Transversal"),
            (Plane::Coronal, "Sagittal"),
            (Plane::Sagittal, "Coronal"),
        ] {
            assert_eq!(plane_title(plane, Some(DECUB)).full, expected, "{plane:?}");
        }
    }

    /// Obliquity is per viewport, not per series: a tilt about x leaves the
    /// column reformat exactly sagittal and tips the other two by the tilt.
    #[test]
    fn a_tilted_gantry_tilts_only_two_of_the_three_views() {
        let iop = tilted_gantry(20.0);
        for plane in [Plane::Axial, Plane::Coronal] {
            let o = classify_plane(plane, iop);
            assert!((o.tilt_deg - 20.0).abs() < 0.01, "{plane:?}: {o:?}");
        }
        let sagittal = classify_plane(Plane::Sagittal, iop);
        assert!(sagittal.tilt_deg < 0.01, "{sagittal:?}");

        assert_eq!(
            plane_title(Plane::Axial, Some(iop)).full,
            "Transversal (20° oblique)"
        );
        assert_eq!(plane_title(Plane::Axial, Some(iop)).short, "Tra 20°");
        assert_eq!(plane_title(Plane::Sagittal, Some(iop)).full, "Sagittal");
    }

    /// Float noise in the direction cosines must not produce a "0° oblique".
    #[test]
    fn a_hairline_tilt_is_not_annotated() {
        let title = plane_title(Plane::Axial, Some(tilted_gantry(0.2)));
        assert_eq!(title.full, "Transversal");
    }

    /// Past the threshold no single name is honest, so both axes are named —
    /// here an in-plane rotation of 45°, which leaves the acquisition plane
    /// transversal but puts both reformats exactly between coronal and sagittal.
    #[test]
    fn a_strongly_oblique_plane_names_both_axes() {
        let c = std::f32::consts::FRAC_1_SQRT_2;
        let iop = [c, c, 0.0, -c, c, 0.0];
        assert_eq!(plane_title(Plane::Axial, Some(iop)).full, "Transversal");
        for plane in [Plane::Coronal, Plane::Sagittal] {
            let title = plane_title(plane, Some(iop));
            assert!(
                title.full.starts_with("Oblique (") && title.full.ends_with("45°)"),
                "{plane:?}: {}",
                title.full
            );
            assert!(
                title.short.starts_with("Obl "),
                "{plane:?}: {}",
                title.short
            );
        }
    }

    /// An exactly diagonal plane must not flip its name between frames.
    #[test]
    fn the_nearest_plane_is_deterministic_on_a_tie() {
        let c = std::f32::consts::FRAC_1_SQRT_2;
        let iop = [c, c, 0.0, -c, c, 0.0];
        let first = plane_title(Plane::Coronal, Some(iop)).full;
        for _ in 0..50 {
            assert_eq!(plane_title(Plane::Coronal, Some(iop)).full, first);
        }
    }

    /// Without an IOP the anatomy is a guess, so the grid name stands — the same
    /// abstention the badge and the edge letters make.
    #[test]
    fn an_unknown_orientation_falls_back_to_the_grid_name() {
        for (plane, expected) in [
            (Plane::Axial, "Transversal"),
            (Plane::Coronal, "Coronal"),
            (Plane::Sagittal, "Sagittal"),
        ] {
            let title = plane_title(plane, None);
            assert_eq!(title.full, expected);
            assert!(title.detail.contains("unknown"), "{}", title.detail);
        }
    }

    /// The hover detail must state the tilt it is annotating, so a label reading
    /// "Ax 20°" in a narrow viewport can still be resolved.
    #[test]
    fn the_detail_carries_the_tilt_and_the_normal() {
        let detail = plane_title(Plane::Axial, Some(tilted_gantry(20.0))).detail;
        assert!(detail.contains("20.0°"), "{detail}");
        assert!(detail.contains("Slice normal"), "{detail}");
    }
}
