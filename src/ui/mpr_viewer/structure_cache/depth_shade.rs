//! Depth cue for raw-mode "ghost" contour pieces.
//!
//! A tilted (HDSS) contour only crosses the displayed slice with part of its
//! ring; the rest is drawn faintly for context (see `raw_contour`). Shading
//! that remainder by how far — and, crucially, on which side — it lies off the
//! plane turns it from "this continues somewhere" into a readable tilt: pieces
//! *behind* the plane (away from the viewer) sink toward the background, pieces
//! *in front* of it (toward the viewer) brighten. Opacity and line width decay
//! mildly in both directions, so the existing "fading out" reading survives and
//! only gains a sign.

use egui::{Color32, Stroke};

use super::super::geometry::{cross3, dot3};
use super::basis::PlaneBasis;

/// Blend target for pieces behind the plane: near-background, but not pure
/// black — dark ROI colours would otherwise collapse into the image.
const BEHIND_TARGET: Color32 = Color32::from_gray(12);
/// Blend target for pieces in front of the plane.
const FRONT_TARGET: Color32 = Color32::from_gray(250);
/// Blend fraction reached at large depth, per side. White saturates faster
/// visually, so the lighter side stops a little short.
const MAX_BEHIND_BLEND: f32 = 0.65;
const MAX_FRONT_BLEND: f32 = 0.55;
/// Opacity (`gamma_multiply` factor) at the slab edge. Ghosts used to be a flat
/// 0.35 regardless of depth.
const ALPHA_NEAR: f32 = 0.45;
/// Opacity far behind the plane: fading toward transparent over the (dark)
/// image *is* darkening, so it reinforces the receding cue.
const ALPHA_BEHIND_FAR: f32 = 0.18;
/// Opacity far in front of the plane. Deliberately close to `ALPHA_NEAR`: the
/// image background is mostly black, so a strong alpha decay would drag the
/// composited colour back toward black and cancel the lightening. The front
/// side conveys distance through width and the blend toward white instead.
const ALPHA_FRONT_FAR: f32 = 0.38;
/// Stroke width (px) at the slab edge and far away — the in-slab contour is
/// 1.25 px, so a ghost never reads as thicker than the recorded geometry.
const WIDTH_NEAR: f32 = 1.2;
const WIDTH_FAR: f32 = 0.7;
/// Depth span (in units of the depth scale) that one drawn sub-segment may
/// cover before a ghost piece is split to keep the ramp smooth.
const SPAN_PER_SUBSEGMENT: f32 = 0.35;
const MAX_SUBSEGMENTS: usize = 8;

/// Sign that turns a patient-space plane offset `dot(p, fixed) − plane_mm` into
/// a viewer-relative depth: `+1` when increasing offset goes *away* from the
/// viewer, `−1` when it comes toward them.
///
/// The viewport draws `basis.u` to the right and `basis.v` downward (upward
/// when `v_flip` is set — coronal / sagittal). In a right-handed patient (LPS)
/// frame, right × down points into the screen, so its projection onto
/// `basis.fixed` is the sign we need. Deriving it from what the viewport
/// actually draws keeps the cue correct for any patient position rather than
/// assuming an anatomical direction: HFS gives axial +1 / coronal +1 /
/// sagittal −1 (the HFS axial image is read from the feet, so superior is
/// behind the plane), while an FFS axial — drawn with the patient's right on
/// screen-right, i.e. read from the head — puts *inferior* behind the plane.
pub(super) fn view_depth_sign(basis: &PlaneBasis, v_flip: bool) -> f32 {
    let down = if v_flip {
        [-basis.v[0], -basis.v[1], -basis.v[2]]
    } else {
        basis.v
    };
    let into_screen = cross3(basis.u, down);
    if dot3(into_screen, basis.fixed) < 0.0 {
        -1.0
    } else {
        1.0
    }
}

/// Distance (mm) over which the depth shading does most of its work: the fade
/// is 63 % complete at `k`, 86 % at `2k`, 95 % at `3k`.
///
/// One image slice thickness is the same order as the distance a tilted ring
/// actually travels out of plane, and — unlike a per-frame measurement of the
/// ghost's own extent — it does not rescale the brightness while scrolling.
/// Floored at the capture slab so a custom slab wider than the slices still
/// gets a gradient rather than an instant jump to the extreme.
pub(super) fn depth_scale_mm(dz: f32, axial_tol_mm: f32) -> f32 {
    dz.max(2.0 * axial_tol_mm).max(0.5)
}

/// Stroke for a ghost piece at viewer-relative `depth_mm` (positive = behind
/// the displayed plane) with depth scale `k_mm`.
pub(super) fn ghost_stroke(base: Color32, depth_mm: f32, k_mm: f32) -> Stroke {
    // Saturating curve rather than a linear fade over a fixed range: a steep
    // tilt can run tens of mm off-plane, and any fixed range would turn its far
    // half back into one flat tone.
    let t = 1.0 - (-(depth_mm.abs()) / k_mm.max(1e-3)).exp();
    let (target, max_blend, alpha_far) = if depth_mm >= 0.0 {
        (BEHIND_TARGET, MAX_BEHIND_BLEND, ALPHA_BEHIND_FAR)
    } else {
        (FRONT_TARGET, MAX_FRONT_BLEND, ALPHA_FRONT_FAR)
    };
    let color = base
        .lerp_to_gamma(target, max_blend * t)
        .gamma_multiply(lerp(ALPHA_NEAR, alpha_far, t));
    Stroke::new(lerp(WIDTH_NEAR, WIDTH_FAR, t), color)
}

/// How many sub-segments a ghost piece spanning `wa..wb` (mm off-plane) must be
/// split into for a smooth ramp.
///
/// Driven by the piece's own depth span, so densely sampled HDSS contours —
/// whose individual edges cover a fraction of a millimetre — stay at one draw
/// call each and cost exactly what they cost before, while a coarse polygon
/// edge crossing several millimetres of depth gets the gradient.
pub(super) fn ghost_subdivisions(wa: f32, wb: f32, k_mm: f32) -> usize {
    let span = (wb - wa).abs();
    let n = (span / (SPAN_PER_SUBSEGMENT * k_mm.max(1e-3))).ceil();
    if !n.is_finite() || n < 1.0 {
        return 1;
    }
    (n as usize).min(MAX_SUBSEGMENTS)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::super::super::types::Plane;
    use super::*;

    const FFS_IOP: [f32; 6] = [-1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    /// Perceptual-ish luminance of a premultiplied colour — i.e. what the
    /// stroke actually looks like composited over the (near-black) image, which
    /// is what the depth cue has to be monotonic in.
    fn luma(c: Color32) -> f32 {
        0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32
    }

    /// `v_flip` is set exactly for the coronal / sagittal viewports, matching
    /// `viewport_render::cells`.
    fn v_flip_for(plane: Plane) -> bool {
        matches!(plane, Plane::Coronal | Plane::Sagittal)
    }

    #[test]
    fn view_depth_sign_matches_display_convention() {
        // HFS: axial is read from the feet (superior behind the plane), coronal
        // from the front (posterior behind), sagittal from the patient's left
        // (so +x — the patient's left — comes toward the viewer).
        for (plane, want) in [
            (Plane::Axial, 1.0),
            (Plane::Coronal, 1.0),
            (Plane::Sagittal, -1.0),
        ] {
            let basis = PlaneBasis::for_plane(plane, None);
            let got = view_depth_sign(&basis, v_flip_for(plane));
            assert_eq!(got, want, "{plane:?}");
        }
        // FFS axial: `fixed` is −z and the image is drawn with the patient's
        // right on screen-right, i.e. read from the head — so "away from the
        // viewer" is *inferior*, which is +fixed again. The cue follows what is
        // drawn, not an anatomical direction.
        let ffs = PlaneBasis::for_plane(Plane::Axial, Some(FFS_IOP));
        assert_eq!(ffs.fixed[2], -1.0, "FFS axial normal points inferiorly");
        assert_eq!(view_depth_sign(&ffs, false), 1.0);
    }

    #[test]
    fn behind_darkens_front_lightens() {
        let base = Color32::from_rgb(128, 128, 128);
        let k = 3.0;
        let near = luma(ghost_stroke(base, 0.0, k).color);
        let behind = luma(ghost_stroke(base, k, k).color);
        let far_behind = luma(ghost_stroke(base, 3.0 * k, k).color);
        let front = luma(ghost_stroke(base, -k, k).color);
        let far_front = luma(ghost_stroke(base, -3.0 * k, k).color);

        assert!(behind < near, "behind must darken: {behind} vs {near}");
        assert!(far_behind < behind, "monotonic: {far_behind} vs {behind}");
        assert!(front > behind, "front must be lighter than behind");
        assert!(far_front > front, "monotonic: {far_front} vs {front}");
    }

    /// A ghost that crosses the slab from one side to the other must not show a
    /// seam at the plane.
    #[test]
    fn shading_is_continuous_at_zero() {
        let base = Color32::from_rgb(200, 60, 60);
        let k = 2.0;
        let plus = ghost_stroke(base, 1e-4, k);
        let minus = ghost_stroke(base, -1e-4, k);
        assert!((luma(plus.color) - luma(minus.color)).abs() < 1.0);
        assert!((plus.width - minus.width).abs() < 1e-3);
        assert!((plus.width - WIDTH_NEAR).abs() < 1e-3);
    }

    #[test]
    fn alpha_and_width_decay_and_floor() {
        let base = Color32::from_rgb(90, 200, 120);
        let k = 2.0;
        let mut prev = ghost_stroke(base, 0.0, k);
        for d in [0.5, 1.0, 2.0, 5.0, 20.0, 200.0] {
            let s = ghost_stroke(base, d, k);
            assert!(s.width <= prev.width + 1e-4, "width rose at {d}");
            assert!(s.color.a() <= prev.color.a(), "alpha rose at {d}");
            assert!(s.width >= WIDTH_FAR - 1e-4, "width below floor at {d}");
            prev = s;
        }
    }

    #[test]
    fn subdivisions_scale_with_depth_span() {
        let k = 3.0;
        assert_eq!(ghost_subdivisions(0.0, 0.2, k), 1, "dense HDSS edge");
        assert_eq!(ghost_subdivisions(-0.1, 0.1, k), 1);
        assert!(ghost_subdivisions(0.0, 4.0, k) > 1, "coarse edge ramps");
        assert_eq!(ghost_subdivisions(-50.0, 50.0, k), MAX_SUBSEGMENTS);
        assert_eq!(ghost_subdivisions(1.0, 1.0, 0.0), 1, "degenerate scale");
    }

    /// A very dark ROI colour must stay distinguishable from the background it
    /// is blended toward, however deep it goes.
    #[test]
    fn dark_roi_colour_stays_visible() {
        let navy = Color32::from_rgb(20, 20, 90);
        let deep = ghost_stroke(navy, 100.0, 2.0).color;
        assert!(deep.a() > 0, "must not become fully transparent");
        // Hue survives: the blue channel still dominates.
        assert!(
            deep.b() > deep.r() && deep.b() > deep.g(),
            "hue lost: {deep:?}"
        );
    }
}
