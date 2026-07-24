use crate::model::{ContourGeometry, Cursor3D};

use super::super::geometry::dot3;
use super::super::types::Plane;
use super::basis::{PlaneBasis, project_uv};

/// Raw-mode contour segments split by how faithfully they belong to the current
/// slice. `solid` is drawn at full opacity; `ghost` is the out-of-slab remainder
/// of tilted polygons that touch the slab, drawn faintly for context (axial
/// only). Planar in-slab contours produce an all-`solid` ring with no `ghost`.
#[derive(Default)]
pub(super) struct RawContourSegments {
    pub(super) solid: Vec<([f32; 2], [f32; 2])>,
    pub(super) ghost: Vec<([f32; 2], [f32; 2])>,
}

pub(super) fn fallback_intersect_segments(
    cg: &ContourGeometry,
    plane: Plane,
    cursor: Cursor3D,
    (dz, dy, dx): (f32, f32, f32),
    basis: &PlaneBasis,
) -> Vec<([f32; 2], [f32; 2])> {
    let (slice_mm, tolerance_mm) = match plane {
        Plane::Axial => (cursor.z * dz, dz.max(0.5)),
        Plane::Coronal => (cursor.y * dy, dy.max(0.5)),
        Plane::Sagittal => (cursor.x * dx, dx.max(0.5)),
    };
    let polylines_mm =
        cg.intersect_plane_basis(basis.fixed, basis.u, basis.v, slice_mm, tolerance_mm);
    let mut out = Vec::new();
    for poly in polylines_mm {
        if poly.len() < 2 {
            continue;
        }
        for i in 0..poly.len() {
            let a = poly[i];
            let b = poly[(i + 1) % poly.len()];
            out.push((a, b));
        }
    }
    out
}

pub(super) fn raw_contour_vertices(
    cg: &ContourGeometry,
    plane: Plane,
    plane_mm: f32,
    (dz, _dy, _dx): (f32, f32, f32),
    basis: &PlaneBasis,
) -> Vec<[f32; 3]> {
    match plane {
        Plane::Axial => raw_axial_vertices(cg, plane_mm, dz, basis),
        Plane::Coronal | Plane::Sagittal => raw_perpendicular_vertices(cg, plane_mm, basis),
    }
}

fn raw_axial_vertices(
    cg: &ContourGeometry,
    plane_mm: f32,
    slice_spacing_mm: f32,
    basis: &PlaneBasis,
) -> Vec<[f32; 3]> {
    // Every recorded point within ±½ slice of the plane, across all contours
    // (a tilted ring contributes only the portion crossing this slab; multiple
    // islands each contribute their own in-slab points).
    let tolerance = (slice_spacing_mm * 0.5).max(0.1);
    let mut out = Vec::new();
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        for p in contour {
            if (dot3(*p, basis.fixed) - plane_mm).abs() <= tolerance {
                out.push(*p);
            }
        }
    }
    out
}

fn raw_perpendicular_vertices(
    cg: &ContourGeometry,
    plane_mm: f32,
    basis: &PlaneBasis,
) -> Vec<[f32; 3]> {
    let mut out = Vec::new();
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        out.extend(contour_crossings_at(contour, basis.fixed, plane_mm));
    }
    out
}

// ── Raw RTSS contour rendering ───────────────────────────────────────────────
//
// Smoothing is bypassed. Contours keep their full 3D geometry, so tilted (HDSS)
// rings are shown faithfully rather than flattened onto the slice.
//
// Axial: each contour is slab-clipped against the current slice (±½ CT slice
// spacing along the viewport's fixed axis). The portion of the recorded edges
// inside the slab is `solid`; the rest of any polygon that touches the slab is
// `ghost` (faint context). Contours that miss the slab entirely draw nothing.
//
// Coronal / sagittal: each contour polygon is intersected with the cutting
// plane; a "rib" joins paired crossings at each contour plane and "ladders"
// bridge adjacent planes — every endpoint carries its own true height along the
// viewport normal, so tilted rings render as slanted ribs. All coordinates are
// projected onto the viewport's `PlaneBasis` axes.

pub(super) fn raw_contour_segments(
    cg: &ContourGeometry,
    plane: Plane,
    plane_mm: f32,
    (dz, _dy, _dx): (f32, f32, f32),
    basis: &PlaneBasis,
) -> RawContourSegments {
    match plane {
        // Axial uses dz to size the slab half-width. Coronal / sagittal pull
        // their in-plane coordinates straight from the contour data, so they
        // don't need dy / dx.
        Plane::Axial => raw_axial_segments(cg, plane_mm, dz, basis),
        Plane::Coronal | Plane::Sagittal => raw_perpendicular_segments(cg, plane_mm, basis),
    }
}

fn raw_axial_segments(
    cg: &ContourGeometry,
    plane_mm: f32,
    slice_spacing_mm: f32,
    basis: &PlaneBasis,
) -> RawContourSegments {
    let tolerance = (slice_spacing_mm * 0.5).max(0.1);
    let mut out = RawContourSegments::default();
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        append_slab_clipped_polygon(contour, plane_mm, tolerance, basis, &mut out);
    }
    out
}

/// Clip one closed polygon against the display slab
/// `|dot(p, basis.fixed) − plane_mm| ≤ tol` and append its projected edges.
///
/// The in-slab portion of each edge goes to `solid`; the out-of-slab remainder
/// goes to `ghost` — but only if the polygon touches the slab at all (otherwise
/// nothing is drawn for it). For a planar contour lying in the slab every edge
/// is fully solid with no ghost, reproducing the historical appearance.
fn append_slab_clipped_polygon(
    contour: &[[f32; 3]],
    plane_mm: f32,
    tol: f32,
    basis: &PlaneBasis,
    out: &mut RawContourSegments,
) {
    let n = contour.len();
    // Per edge: the solid parametric sub-interval [t0, t1] ⊆ [0, 1], or None
    // when the edge lies entirely outside the slab.
    let mut intervals: Vec<Option<(f32, f32)>> = Vec::with_capacity(n);
    let mut touches = false;
    for i in 0..n {
        let interval = edge_slab_interval(contour[i], contour[(i + 1) % n], plane_mm, tol, basis);
        touches |= interval.is_some();
        intervals.push(interval);
    }
    if !touches {
        return;
    }
    for i in 0..n {
        let pa = project_uv(contour[i], basis);
        let pb = project_uv(contour[(i + 1) % n], basis);
        match intervals[i] {
            Some((t0, t1)) => {
                let s0 = lerp2(pa, pb, t0);
                let s1 = lerp2(pa, pb, t1);
                out.solid.push((s0, s1));
                if t0 > 1e-4 {
                    out.ghost.push((pa, s0));
                }
                if t1 < 1.0 - 1e-4 {
                    out.ghost.push((s1, pb));
                }
            }
            None => out.ghost.push((pa, pb)),
        }
    }
}

/// Parametric sub-interval of edge `(a, b)` inside the slab
/// `|dot(p, fixed) − plane_mm| ≤ tol`, as `[t0, t1] ⊆ [0, 1]`, or None.
fn edge_slab_interval(
    a: [f32; 3],
    b: [f32; 3],
    plane_mm: f32,
    tol: f32,
    basis: &PlaneBasis,
) -> Option<(f32, f32)> {
    let wa = dot3(a, basis.fixed) - plane_mm;
    let wb = dot3(b, basis.fixed) - plane_mm;
    let dw = wb - wa;
    if dw.abs() < 1e-6 {
        // Edge parallel to the slab: fully in or fully out.
        return (wa.abs() <= tol).then_some((0.0, 1.0));
    }
    // w(t) = wa + t·dw crosses ±tol at these two parameters.
    let ta = (-tol - wa) / dw;
    let tb = (tol - wa) / dw;
    let t0 = ta.min(tb).max(0.0);
    let t1 = ta.max(tb).min(1.0);
    (t0 < t1).then_some((t0, t1))
}

#[inline]
fn lerp2(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]
}

/// For coronal or sagittal slices, find each contour's polygon crossings with
/// the cutting plane (`basis.fixed = plane_mm`), draw a "rib" at the contour
/// plane between paired crossings, and bridge adjacent contour planes with
/// straight lines. Each crossing keeps its own `[u, v]` projection (in-plane
/// coordinate along `basis.u`, height along `basis.v` = the volume normal), so
/// tilted contours produce slanted ribs and ladders rather than flat ones. The
/// per-contour mean height is used only to order the planes along the normal.
fn raw_perpendicular_segments(
    cg: &ContourGeometry,
    plane_mm: f32,
    basis: &PlaneBasis,
) -> RawContourSegments {
    // Per contour plane: (mean height along basis.v used for ordering, crossings
    // as [u, v] sorted by u).
    let mut per_contour: Vec<(f32, Vec<[f32; 2]>)> = Vec::new();
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        let crossings = contour_crossings_at(contour, basis.fixed, plane_mm);
        if crossings.is_empty() {
            continue;
        }
        let order_v = contour_mean_proj(contour, basis.v);
        let mut uv: Vec<[f32; 2]> = crossings
            .into_iter()
            .map(|p| [dot3(p, basis.u), dot3(p, basis.v)])
            .collect();
        uv.sort_by(|a, b| a[0].partial_cmp(&b[0]).unwrap_or(std::cmp::Ordering::Equal));
        per_contour.push((order_v, uv));
    }
    per_contour.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    let mut solid = Vec::new();

    // Ribs at each contour plane: pair consecutive crossings (entry/exit); each
    // endpoint carries its own true height.
    for (_, uv) in &per_contour {
        for pair in uv.chunks(2) {
            if pair.len() == 2 {
                solid.push((pair[0], pair[1]));
            }
        }
    }

    // Ladders between adjacent contour planes: connect matching crossings.
    for i in 0..per_contour.len().saturating_sub(1) {
        let (_, uv_a) = &per_contour[i];
        let (_, uv_b) = &per_contour[i + 1];
        let n = uv_a.len().min(uv_b.len());
        for k in 0..n {
            solid.push((uv_a[k], uv_b[k]));
        }
    }

    RawContourSegments {
        solid,
        ghost: Vec::new(),
    }
}

/// Mean projection of a contour's points onto `axis` (mm).
fn contour_mean_proj(contour: &[[f32; 3]], axis: [f32; 3]) -> f32 {
    let sum: f32 = contour.iter().map(|p| dot3(*p, axis)).sum();
    sum / contour.len() as f32
}

/// Edges of `contour` crossing the plane `dot(p, axis) == plane_mm`. For an
/// axial contour each crossing is a 3D point on the polygon boundary at the
/// slice plane.
fn contour_crossings_at(contour: &[[f32; 3]], axis: [f32; 3], plane_mm: f32) -> Vec<[f32; 3]> {
    let n = contour.len();
    let mut out = Vec::new();
    for i in 0..n {
        let a = contour[i];
        let b = contour[(i + 1) % n];
        let da = dot3(a, axis) - plane_mm;
        let db = dot3(b, axis) - plane_mm;
        // Skip edges that lie fully on the same side or fully on the plane.
        if da * db > 0.0 {
            continue;
        }
        let denom = da - db;
        if denom.abs() < 1e-6 {
            continue;
        }
        let t = da / denom;
        out.push([
            a[0] + t * (b[0] - a[0]),
            a[1] + t * (b[1] - a[1]),
            a[2] + t * (b[2] - a[2]),
        ]);
    }
    out
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ContourSamplingMetadata;

    const FFS_IOP: [f32; 6] = [-1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    /// Axis-parallel rectangle contour in patient-local mm at height `z`.
    fn rect_contour(x0: f32, x1: f32, y0: f32, y1: f32, z: f32) -> Vec<[f32; 3]> {
        vec![[x0, y0, z], [x1, y0, z], [x1, y1, z], [x0, y1, z]]
    }

    /// Rectangle in x/y whose z rises linearly with y (tilt about the row axis):
    /// z = z_at_y0 at y0, z = z_at_y1 at y1.
    fn tilted_rect(
        x0: f32,
        x1: f32,
        y0: f32,
        y1: f32,
        z_at_y0: f32,
        z_at_y1: f32,
    ) -> Vec<[f32; 3]> {
        vec![
            [x0, y0, z_at_y0],
            [x1, y0, z_at_y0],
            [x1, y1, z_at_y1],
            [x0, y1, z_at_y1],
        ]
    }

    fn contour_geometry(contours: Vec<Vec<[f32; 3]>>) -> ContourGeometry {
        ContourGeometry {
            sampling_geometry: None,
            contour_sampling: vec![ContourSamplingMetadata::default(); contours.len()],
            contours,
        }
    }

    /// Regression pin for HFS: identity IOP must reproduce the historical
    /// index-based projection exactly.
    #[test]
    fn identity_axial_raw_segments_unchanged() {
        let cg = contour_geometry(vec![rect_contour(10.0, 30.0, 20.0, 40.0, 14.0)]);
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let segs = raw_contour_segments(&cg, Plane::Axial, 14.0, (2.0, 1.0, 1.0), &basis);
        assert_eq!(segs.solid.len(), 4);
        assert!(
            segs.ghost.is_empty(),
            "planar in-slab contour must have no ghost"
        );
        for (a, b) in &segs.solid {
            for p in [a, b] {
                assert!(
                    (10.0..=30.0).contains(&p[0]) && (20.0..=40.0).contains(&p[1]),
                    "identity projection moved a vertex: {p:?}"
                );
            }
        }
    }

    /// FFS (`col_dir = −x`, `normal = −z`): the volume origin sits at the
    /// max-x / max-z patient corner, so patient-local contours have x ≤ 0 and
    /// z ≤ 0 while the slice offset `cursor.z · dz` is ≥ 0. The old identity
    /// mapping drew nothing here; the basis projection must find the contour
    /// and mirror u = −x into voxel-grid mm.
    #[test]
    fn ffs_axial_raw_segments_present_and_mirrored() {
        let cg = contour_geometry(vec![rect_contour(-30.0, -10.0, 20.0, 40.0, -14.0)]);
        let basis = PlaneBasis::for_plane(Plane::Axial, Some(FFS_IOP));
        let segs = raw_contour_segments(&cg, Plane::Axial, 14.0, (2.0, 1.0, 1.0), &basis);
        assert_eq!(segs.solid.len(), 4, "FFS axial slice must find the contour");
        assert!(segs.ghost.is_empty(), "planar in-slab contour: no ghost");
        for (a, b) in &segs.solid {
            for p in [a, b] {
                assert!(
                    (10.0..=30.0).contains(&p[0]),
                    "u = −x must be mirrored, got {p:?}"
                );
                assert!((20.0..=40.0).contains(&p[1]), "v = y unchanged, got {p:?}");
            }
        }
    }

    #[test]
    fn ffs_coronal_raw_segments_mirrored_in_u_and_v() {
        let cg = contour_geometry(vec![
            rect_contour(-30.0, -10.0, 20.0, 40.0, -10.0),
            rect_contour(-30.0, -10.0, 20.0, 40.0, -12.0),
        ]);
        let basis = PlaneBasis::for_plane(Plane::Coronal, Some(FFS_IOP));
        // Coronal fixed axis = row_dir = +y; slice through the rectangles.
        let segs = raw_contour_segments(&cg, Plane::Coronal, 25.0, (2.0, 1.0, 1.0), &basis);
        assert!(
            !segs.solid.is_empty(),
            "FFS coronal slice must cross the contours"
        );
        assert!(segs.ghost.is_empty(), "perpendicular views have no ghost");
        for (a, b) in &segs.solid {
            for p in [a, b] {
                assert!((10.0..=30.0).contains(&p[0]), "u = −x, got {p:?}");
                assert!((10.0..=12.0).contains(&p[1]), "v = −z, got {p:?}");
            }
        }
    }

    /// Tilted contour (z rises with y): only the band of recorded edges within
    /// ±½ slice of the plane is `solid`; the rest is `ghost`.
    #[test]
    fn tilted_axial_contour_clips_to_slab_with_ghost() {
        // z = 10 + y/2 over y ∈ [0, 20]. Plane at z = 12, dz = 2 → tol = 1 →
        // slab z ∈ [11, 13] → y ∈ [2, 6].
        let cg = contour_geometry(vec![tilted_rect(0.0, 20.0, 0.0, 20.0, 10.0, 20.0)]);
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let segs = raw_contour_segments(&cg, Plane::Axial, 12.0, (2.0, 1.0, 1.0), &basis);

        assert!(!segs.solid.is_empty(), "tilted contour must cross the slab");
        for (a, b) in &segs.solid {
            for p in [a, b] {
                assert!(
                    (2.0 - 1e-3..=6.0 + 1e-3).contains(&p[1]),
                    "solid endpoint outside slab band y∈[2,6]: {p:?}"
                );
            }
        }
        assert!(
            !segs.ghost.is_empty(),
            "the out-of-slab remainder must be ghosted"
        );
        assert!(
            segs.ghost
                .iter()
                .any(|(a, b)| a[1] < 2.0 - 1e-3 || b[1] < 2.0 - 1e-3),
            "ghost must include the y=0 edge below the slab"
        );
    }

    /// A planar contour nowhere near the plane draws nothing at all — no solid,
    /// no ghost.
    #[test]
    fn axial_contour_outside_slab_draws_nothing() {
        let cg = contour_geometry(vec![rect_contour(10.0, 30.0, 20.0, 40.0, 20.0)]);
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let segs = raw_contour_segments(&cg, Plane::Axial, 12.0, (2.0, 1.0, 1.0), &basis);
        assert!(segs.solid.is_empty(), "off-slab contour must have no solid");
        assert!(segs.ghost.is_empty(), "off-slab contour must have no ghost");
    }

    /// Multiple disjoint islands in the same slab all draw (the old
    /// single-best-contour selection dropped every island but one).
    #[test]
    fn axial_multi_island_draws_all_contours() {
        let cg = contour_geometry(vec![
            rect_contour(10.0, 20.0, 10.0, 20.0, 14.0),
            rect_contour(40.0, 50.0, 40.0, 50.0, 14.0),
        ]);
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let segs = raw_contour_segments(&cg, Plane::Axial, 14.0, (2.0, 1.0, 1.0), &basis);
        assert_eq!(segs.solid.len(), 8, "both 4-edge islands must draw");
        assert!(segs.ghost.is_empty());
    }

    /// The same tilt sliced sagittally: the rib connecting the two crossings
    /// must be slanted (endpoints at different heights), not flat at the mean.
    #[test]
    fn tilted_sagittal_rib_is_slanted() {
        // z = 10 + y/2. Sagittal plane x = 10 (fixed = +x). The two crossings
        // are on the y=0 (z=10) and y=20 (z=20) edges. Sagittal basis: u=+y,
        // v=+z → rib from [0, 10] to [20, 20].
        let cg = contour_geometry(vec![tilted_rect(0.0, 20.0, 0.0, 20.0, 10.0, 20.0)]);
        let basis = PlaneBasis::for_plane(Plane::Sagittal, None);
        let segs = raw_contour_segments(&cg, Plane::Sagittal, 10.0, (2.0, 1.0, 1.0), &basis);
        assert_eq!(segs.solid.len(), 1, "one rib expected");
        let (a, b) = segs.solid[0];
        let (lo, hi) = if a[0] <= b[0] { (a, b) } else { (b, a) };
        assert!((lo[0] - 0.0).abs() < 1e-3 && (lo[1] - 10.0).abs() < 1e-3, "{lo:?}");
        assert!((hi[0] - 20.0).abs() < 1e-3 && (hi[1] - 20.0).abs() < 1e-3, "{hi:?}");
        assert!(
            (a[1] - b[1]).abs() > 1.0,
            "rib must be slanted, not flat: {a:?} {b:?}"
        );
    }

    /// Only recorded points inside the slab are returned as raw vertex dots.
    #[test]
    fn tilted_axial_vertices_only_in_slab() {
        // Hexagon-ish contour with one vertex sitting exactly on the slab.
        let cg = contour_geometry(vec![vec![
            [0.0, 0.0, 10.0],
            [20.0, 0.0, 10.0],
            [20.0, 8.0, 12.0], // z = 12 → inside slab z∈[11,13]
            [10.0, 12.0, 14.0],
            [0.0, 8.0, 12.0], // z = 12 → inside slab
        ]]);
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let verts = raw_contour_vertices(&cg, Plane::Axial, 12.0, (2.0, 1.0, 1.0), &basis);
        assert_eq!(verts.len(), 2, "only the two z=12 vertices are in-slab");
        for v in &verts {
            assert!((v[2] - 12.0).abs() < 1e-3, "in-slab vertex has z=12: {v:?}");
        }
    }

    #[test]
    fn ffs_fallback_segments_present_and_mirrored() {
        let cg = contour_geometry(vec![rect_contour(-30.0, -10.0, 20.0, 40.0, -14.0)]);
        let basis = PlaneBasis::for_plane(Plane::Axial, Some(FFS_IOP));
        // cursor.z = 7 slices × dz 2 mm → voxel-grid plane at 14 mm, which the
        // FFS basis maps to patient-local z = −14.
        let cursor = Cursor3D::new(0.0, 0.0, 7.0);
        let segs = fallback_intersect_segments(&cg, Plane::Axial, cursor, (2.0, 1.0, 1.0), &basis);
        assert!(!segs.is_empty(), "FFS fallback slice must find the contour");
        for (a, b) in &segs {
            for p in [a, b] {
                assert!(
                    (10.0..=30.0).contains(&p[0]) && (20.0..=40.0).contains(&p[1]),
                    "fallback vertex off the mirrored rectangle: {p:?}"
                );
            }
        }
    }
}
