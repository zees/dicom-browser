use crate::model::{ContourGeometry, Cursor3D};

use super::super::geometry::dot3;
use super::super::types::Plane;
use super::basis::{PlaneBasis, project_uv};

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
    let tolerance = (slice_spacing_mm * 0.5).max(0.1);
    let mut best_contour: Option<&Vec<[f32; 3]>> = None;
    let mut best_dist = f32::INFINITY;
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        let w = contour_mean_proj(contour, basis.fixed);
        let d = (w - plane_mm).abs();
        if d < best_dist && d <= tolerance {
            best_dist = d;
            best_contour = Some(contour);
        }
    }
    match best_contour {
        Some(c) => c.clone(),
        None => Vec::new(),
    }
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
// Smoothing is bypassed. In axial we snap to the nearest contour plane (within
// ½ CT slice spacing along the viewport's fixed axis) and draw the recorded
// polygon edges; outside that tolerance we draw nothing. In coronal / sagittal
// we intersect each contour polygon with the cutting plane and bridge adjacent
// contour planes with straight line segments, plus a "rib" between paired
// crossings at each contour plane itself. All coordinates are projected onto
// the viewport's `PlaneBasis` axes.

pub(super) fn raw_contour_segments(
    cg: &ContourGeometry,
    plane: Plane,
    plane_mm: f32,
    (dz, _dy, _dx): (f32, f32, f32),
    basis: &PlaneBasis,
) -> Vec<([f32; 2], [f32; 2])> {
    match plane {
        // Axial uses dz to size the snap tolerance. Coronal / sagittal pull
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
) -> Vec<([f32; 2], [f32; 2])> {
    let tolerance = (slice_spacing_mm * 0.5).max(0.1);
    let mut best_contour: Option<&Vec<[f32; 3]>> = None;
    let mut best_dist = f32::INFINITY;
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        let w = contour_mean_proj(contour, basis.fixed);
        let d = (w - plane_mm).abs();
        if d < best_dist && d <= tolerance {
            best_dist = d;
            best_contour = Some(contour);
        }
    }

    let Some(contour) = best_contour else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(contour.len());
    let n = contour.len();
    for i in 0..n {
        let a = contour[i];
        let b = contour[(i + 1) % n];
        out.push((project_uv(a, basis), project_uv(b, basis)));
    }
    out
}

/// For coronal or sagittal slices, find each contour's polygon crossings with
/// the cutting plane (`basis.fixed = plane_mm`), draw a "rib" at the contour
/// plane between paired crossings, and bridge adjacent contour planes with
/// straight lines. In-plane coordinates come from `basis.u`; the contour-plane
/// height from `basis.v` (the volume normal).
fn raw_perpendicular_segments(
    cg: &ContourGeometry,
    plane_mm: f32,
    basis: &PlaneBasis,
) -> Vec<([f32; 2], [f32; 2])> {
    // Per contour plane: (height along basis.v, sorted in-plane u coords).
    let mut per_contour: Vec<(f32, Vec<f32>)> = Vec::new();
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        let crossings = contour_crossings_at(contour, basis.fixed, plane_mm);
        if crossings.is_empty() {
            continue;
        }
        let z = contour_mean_proj(contour, basis.v);
        let mut xs: Vec<f32> = crossings.into_iter().map(|p| dot3(p, basis.u)).collect();
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        per_contour.push((z, xs));
    }
    per_contour.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    let mut out = Vec::new();

    // Ribs at each contour plane: pair consecutive crossings (entry/exit).
    for (z, xs) in &per_contour {
        for pair in xs.chunks(2) {
            if pair.len() == 2 {
                out.push(([pair[0], *z], [pair[1], *z]));
            }
        }
    }

    // Ladders between adjacent contour planes.
    for i in 0..per_contour.len().saturating_sub(1) {
        let (z_a, xs_a) = &per_contour[i];
        let (z_b, xs_b) = &per_contour[i + 1];
        let n = xs_a.len().min(xs_b.len());
        for k in 0..n {
            out.push(([xs_a[k], *z_a], [xs_b[k], *z_b]));
        }
    }

    out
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
        assert_eq!(segs.len(), 4);
        for (a, b) in &segs {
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
        assert_eq!(segs.len(), 4, "FFS axial slice must find the contour");
        for (a, b) in &segs {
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
            !segs.is_empty(),
            "FFS coronal slice must cross the contours"
        );
        for (a, b) in &segs {
            for p in [a, b] {
                assert!((10.0..=30.0).contains(&p[0]), "u = −x, got {p:?}");
                assert!((10.0..=12.0).contains(&p[1]), "v = −z, got {p:?}");
            }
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
