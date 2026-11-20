use crate::config::ContourCapture;
use crate::model::{ContourGeometry, Cursor3D, SamplingGeometrySource, VolumeGeometry};

use super::super::geometry::dot3;
use super::super::reference_check::ContourPlacement;
use super::super::types::Plane;
use super::basis::{PlaneBasis, project_uv};

/// Half-width (mm) of the raw-mode axial capture slab for one ROI: how far a
/// recorded contour plane may sit from the current slice and still be drawn.
///
/// `fixed` is the viewport's slice-normal axis (`PlaneBasis::fixed`), `dz` the
/// displayed slot's distance to its nearer neighbouring slot
/// ([`VolumeGeometry::slot_gap_mm`]; the slice spacing on a uniform axis), so
/// on a non-uniform axis a slot never captures a contour lying closer to its
/// neighbour. `Auto` shrinks the slab to half the *contour* plane spacing when
/// that is finer than the image slices (dense HDSS stacks), so each axial slice
/// shows only its nearest recorded plane; for 1:1 (BRTO) data it equals the
/// legacy `½·dz`.
pub(super) fn axial_capture_tolerance_mm(
    cg: &ContourGeometry,
    dz: f32,
    fixed: [f32; 3],
    capture: ContourCapture,
    custom_mm: f32,
) -> f32 {
    match capture {
        ContourCapture::SliceSpacing => (dz * 0.5).max(0.1),
        ContourCapture::Custom => custom_mm.max(0.05),
        ContourCapture::Auto => {
            let gap = contour_plane_gap(cg, fixed).unwrap_or(dz);
            (0.5 * dz.min(gap)).max(0.1)
        }
    }
}

/// Spacing between this ROI's recorded contour planes along `fixed`, if it can
/// be determined: the declared Source-Pixel-Planes slice spacing, else the
/// median gap between the contours' mean offsets. `None` when there is only a
/// single plane (caller falls back to the image slice spacing).
///
/// Only an HDSS ROI's own declaration is trusted. A `ReferencedImage` sampling
/// geometry's slice spacing is a copy of the referenced image's header — the
/// value plan-76 distrusts — so referenced data always uses the measured gaps.
fn contour_plane_gap(cg: &ContourGeometry, fixed: [f32; 3]) -> Option<f32> {
    if let Some(g) = cg.sampling_geometry.as_ref()
        && matches!(g.source, SamplingGeometrySource::SourcePixelPlanes)
        && let Some(s) = g.slice_spacing
        && s > 0.0
    {
        return Some(s);
    }
    let mut offsets: Vec<f32> = cg
        .contours
        .iter()
        .filter(|c| c.len() >= 3)
        .map(|c| contour_mean_proj(c, fixed))
        .collect();
    if offsets.len() < 2 {
        return None;
    }
    offsets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut gaps: Vec<f32> = offsets
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|g| *g > 1e-3)
        .collect();
    if gaps.is_empty() {
        return None;
    }
    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(gaps[gaps.len() / 2])
}

/// Raw-mode contour segments split by how they should be drawn. `solid` is the
/// recorded geometry at full opacity (axial slab-clipped edges, or coronal /
/// sagittal ribs). `ghost` is the out-of-slab remainder of tilted polygons,
/// drawn faintly for context and depth-shaded by how far off-plane it lies
/// (axial only). `dashed` holds the coronal / sagittal "ladder" connectors
/// between adjacent contour planes — invented connectivity, not recorded data,
/// so it is drawn dashed and only for tilted (HDSS) stacks where it conveys the
/// plane-to-plane shear.
#[derive(Default)]
pub(super) struct RawContourSegments {
    pub(super) solid: Vec<([f32; 2], [f32; 2])>,
    pub(super) ghost: Vec<GhostSegment>,
    pub(super) dashed: Vec<([f32; 2], [f32; 2])>,
}

/// One out-of-slab ghost piece: the projected endpoints plus each endpoint's
/// signed offset from the displayed plane along `basis.fixed` (mm). The sign is
/// in patient space; the viewport turns it into a viewer-relative depth (see
/// `depth_shade::view_depth_sign`) to decide which end fades dark and which
/// fades light.
pub(super) struct GhostSegment {
    pub(super) a: [f32; 2],
    pub(super) b: [f32; 2],
    pub(super) wa: f32,
    pub(super) wb: f32,
}

pub(super) fn fallback_intersect_segments(
    cg: &ContourGeometry,
    plane: Plane,
    cursor: Cursor3D,
    geom: &VolumeGeometry,
    basis: &PlaneBasis,
) -> Vec<([f32; 2], [f32; 2])> {
    let (dy, dx) = (geom.row_mm(), geom.col_mm());
    let (slice_mm, tolerance_mm) = match plane {
        // The displayed acquired slice, at its own position.
        Plane::Axial => {
            let z = cursor.axial_index();
            (geom.slot_to_mm(z as f32), geom.slot_gap_mm(z).max(0.5))
        }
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

/// Where a raw-mode vertex sits in its source contour's recorded point list.
/// The seam of a closed polygon — its first and last stored point — is drawn as
/// an open circle rather than a filled dot, which makes the point ordering (and
/// hence the winding start) visible. Coronal / sagittal crossings are computed
/// on the fly rather than recorded, so they are always `Interior`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RawVertexKind {
    First,
    Last,
    Interior,
}

/// One raw-mode vertex dot: the recorded point (patient-local mm) plus its role
/// in the source contour.
pub(super) struct RawVertex {
    pub(super) pos: [f32; 3],
    pub(super) kind: RawVertexKind,
}

/// Which acquired slot the axial viewport shows, and where each of the ROI's
/// contours belongs (BRTO reference check, plan-76 §3.4). A contour placed on a
/// slot by its image reference is drawn on that slot — entirely, and nowhere
/// else — instead of by slab distance; every other contour keeps the slab.
#[derive(Clone, Copy)]
pub(super) struct AxialSlot<'a> {
    pub(super) slot: usize,
    pub(super) placements: Option<&'a [ContourPlacement]>,
}

impl AxialSlot<'_> {
    /// `Some(shown)` for a contour placed by reference, `None` for slab capture.
    fn placed(&self, contour: usize) -> Option<bool> {
        match self.placements?.get(contour)? {
            ContourPlacement::OnSlot { z, .. } => Some(*z == self.slot),
            ContourPlacement::Unreferenced | ContourPlacement::MissingInstance => None,
        }
    }
}

#[cfg(test)]
pub(super) fn raw_contour_vertices(
    cg: &ContourGeometry,
    plane: Plane,
    plane_mm: f32,
    axial_tol_mm: f32,
    basis: &PlaneBasis,
) -> Vec<RawVertex> {
    raw_contour_vertices_on(cg, plane, plane_mm, axial_tol_mm, basis, None)
}

/// [`raw_contour_vertices`] with the axial viewport's reference placement.
pub(super) fn raw_contour_vertices_on(
    cg: &ContourGeometry,
    plane: Plane,
    plane_mm: f32,
    axial_tol_mm: f32,
    basis: &PlaneBasis,
    slot: Option<AxialSlot<'_>>,
) -> Vec<RawVertex> {
    match plane {
        Plane::Axial => raw_axial_vertices(cg, plane_mm, axial_tol_mm, basis, slot),
        Plane::Coronal | Plane::Sagittal => raw_perpendicular_vertices(cg, plane_mm, basis),
    }
}

fn raw_axial_vertices(
    cg: &ContourGeometry,
    plane_mm: f32,
    tolerance: f32,
    basis: &PlaneBasis,
    slot: Option<AxialSlot<'_>>,
) -> Vec<RawVertex> {
    // Every recorded point within the capture slab, across all contours (a
    // tilted ring contributes only the portion crossing this slab; multiple
    // islands each contribute their own in-slab points).
    let mut out = Vec::new();
    for (k, contour) in cg.contours.iter().enumerate() {
        if contour.len() < 3 {
            continue;
        }
        let placed = slot.and_then(|s| s.placed(k));
        if placed == Some(false) {
            continue;
        }
        let last = contour.len() - 1;
        for (i, p) in contour.iter().enumerate() {
            if placed == Some(true) || (dot3(*p, basis.fixed) - plane_mm).abs() <= tolerance {
                let kind = if i == 0 {
                    RawVertexKind::First
                } else if i == last {
                    RawVertexKind::Last
                } else {
                    RawVertexKind::Interior
                };
                out.push(RawVertex { pos: *p, kind });
            }
        }
    }
    out
}

fn raw_perpendicular_vertices(
    cg: &ContourGeometry,
    plane_mm: f32,
    basis: &PlaneBasis,
) -> Vec<RawVertex> {
    let mut out = Vec::new();
    for contour in &cg.contours {
        if contour.len() < 3 {
            continue;
        }
        out.extend(
            contour_crossings_at(contour, basis.fixed, plane_mm)
                .into_iter()
                .map(|pos| RawVertex {
                    pos,
                    kind: RawVertexKind::Interior,
                }),
        );
    }
    out
}

// ── Raw RTSS contour rendering ───────────────────────────────────────────────
//
// Smoothing is bypassed. Contours keep their full 3D geometry, so tilted (HDSS)
// rings are shown faithfully rather than flattened onto the slice.
//
// Axial: each contour is slab-clipped against the current slice (capture slab
// half-width `axial_tol_mm` along the viewport's fixed axis; see
// `axial_capture_tolerance_mm`). The portion of the recorded edges inside the
// slab is `solid`; the rest of any polygon that touches the slab is `ghost`
// (faint context). Contours that miss the slab entirely draw nothing.
//
// Coronal / sagittal: each contour polygon is intersected with the cutting
// plane; a "rib" joins paired crossings at each contour plane and "ladders"
// bridge adjacent planes — every endpoint carries its own true height along the
// viewport normal, so tilted rings render as slanted ribs. All coordinates are
// projected onto the viewport's `PlaneBasis` axes.

#[cfg(test)]
pub(super) fn raw_contour_segments(
    cg: &ContourGeometry,
    plane: Plane,
    plane_mm: f32,
    axial_tol_mm: f32,
    basis: &PlaneBasis,
) -> RawContourSegments {
    raw_contour_segments_on(cg, plane, plane_mm, axial_tol_mm, basis, None)
}

/// [`raw_contour_segments`] with the axial viewport's reference placement.
pub(super) fn raw_contour_segments_on(
    cg: &ContourGeometry,
    plane: Plane,
    plane_mm: f32,
    axial_tol_mm: f32,
    basis: &PlaneBasis,
    slot: Option<AxialSlot<'_>>,
) -> RawContourSegments {
    match plane {
        Plane::Axial => raw_axial_segments(cg, plane_mm, axial_tol_mm, basis, slot),
        Plane::Coronal | Plane::Sagittal => raw_perpendicular_segments(cg, plane_mm, basis),
    }
}

fn raw_axial_segments(
    cg: &ContourGeometry,
    plane_mm: f32,
    tolerance: f32,
    basis: &PlaneBasis,
    slot: Option<AxialSlot<'_>>,
) -> RawContourSegments {
    let mut out = RawContourSegments::default();
    for (k, contour) in cg.contours.iter().enumerate() {
        if contour.len() < 2 {
            continue;
        }
        let closed = contour_is_closed(cg, k);
        if closed && contour.len() < 3 {
            continue;
        }
        // A contour placed on its referenced image is drawn whole on that
        // slot (an unbounded slab around its own plane), and nowhere else.
        let (plane_k, tol_k) = match slot.and_then(|s| s.placed(k)) {
            Some(false) => continue,
            Some(true) => (plane_mm, f32::INFINITY),
            None => (plane_mm, tolerance),
        };
        append_slab_clipped_polygon(contour, closed, plane_k, tol_k, basis, &mut out);
    }
    out
}

/// Clip one polygon against the display slab
/// `|dot(p, basis.fixed) − plane_mm| ≤ tol` and append its projected edges.
/// An open contour (`closed == false`) has no edge from its last point back to
/// its first.
///
/// The in-slab portion of each edge goes to `solid`; the out-of-slab remainder
/// goes to `ghost` — tagged with the signed plane offset of both its endpoints,
/// so the painter can shade it by depth — but only if the polygon touches the
/// slab at all (otherwise nothing is drawn for it). For a planar contour lying
/// in the slab every edge is fully solid with no ghost, reproducing the
/// historical appearance.
fn append_slab_clipped_polygon(
    contour: &[[f32; 3]],
    closed: bool,
    plane_mm: f32,
    tol: f32,
    basis: &PlaneBasis,
    out: &mut RawContourSegments,
) {
    let n = contour.len();
    let edges = if closed { n } else { n - 1 };
    // Signed offset of every recorded point from the displayed plane; edge i
    // spans offsets[i] → offsets[i+1].
    let offsets: Vec<f32> = contour
        .iter()
        .map(|p| dot3(*p, basis.fixed) - plane_mm)
        .collect();
    // Per edge: the solid parametric sub-interval [t0, t1] ⊆ [0, 1], or None
    // when the edge lies entirely outside the slab.
    let mut intervals: Vec<Option<(f32, f32)>> = Vec::with_capacity(edges);
    let mut touches = false;
    for i in 0..edges {
        let interval = edge_slab_interval(offsets[i], offsets[(i + 1) % n], tol);
        touches |= interval.is_some();
        intervals.push(interval);
    }
    if !touches {
        return;
    }
    for i in 0..edges {
        let pa = project_uv(contour[i], basis);
        let pb = project_uv(contour[(i + 1) % n], basis);
        let (wa, wb) = (offsets[i], offsets[(i + 1) % n]);
        // Offset at parameter t along the edge (offsets are linear in t).
        let w_at = |t: f32| wa + t * (wb - wa);
        match intervals[i] {
            Some((t0, t1)) => {
                let s0 = lerp2(pa, pb, t0);
                let s1 = lerp2(pa, pb, t1);
                out.solid.push((s0, s1));
                if t0 > 1e-4 {
                    out.ghost.push(GhostSegment {
                        a: pa,
                        b: s0,
                        wa,
                        wb: w_at(t0),
                    });
                }
                if t1 < 1.0 - 1e-4 {
                    out.ghost.push(GhostSegment {
                        a: s1,
                        b: pb,
                        wa: w_at(t1),
                        wb,
                    });
                }
            }
            None => out.ghost.push(GhostSegment {
                a: pa,
                b: pb,
                wa,
                wb,
            }),
        }
    }
}

/// Parametric sub-interval of an edge inside the slab
/// `|dot(p, fixed) − plane_mm| ≤ tol`, as `[t0, t1] ⊆ [0, 1]`, or None. `wa` /
/// `wb` are the edge endpoints' signed offsets from the plane.
fn edge_slab_interval(wa: f32, wb: f32, tol: f32) -> Option<(f32, f32)> {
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

/// A "rib": the span of one contour across the cutting plane, as its two
/// crossing endpoints `(left, right)` ordered by `u`. Each endpoint carries its
/// own `[u, v]` (in-plane coordinate along `basis.u`, height along `basis.v`),
/// so tilted contours yield slanted ribs.
type Rib = ([f32; 2], [f32; 2]);

/// For coronal or sagittal slices: intersect each contour plane with the
/// cutting plane (`basis.fixed = plane_mm`) and draw a `solid` rib between each
/// entry/exit pair.
///
/// Crossings are paired per **plane**, not per contour: the crossings of every
/// closed contour recorded on one plane are merged, sorted along `u` and paired
/// consecutively. That is the even-odd (XOR) rule the mesh applies, so a
/// contour nested in another cuts a gap into its rib — a ring gives two ribs,
/// not one full span. Disjoint islands give the same ribs as pairing each
/// contour on its own. Open and point contours bound no area and are skipped.
///
/// Adjacent contour planes are additionally bridged by `dashed` "ladder" walls,
/// but only when the ribs actually **slant** in this view — i.e. the contours
/// are tilted (HDSS) as seen here. A stack that reads flat in this view (axial,
/// or tilted about this view's in-plane axis) omits the ladders entirely, since
/// they'd be redundant vertical walls that imply a smoothness the raw data
/// doesn't have. Contours are grouped into planes by mean height so islands on
/// one slice are never laddered to each other; adjacent groups are connected
/// only where ribs overlap in `u` (left-to-left, right-to-right), never by index.
fn raw_perpendicular_segments(
    cg: &ContourGeometry,
    plane_mm: f32,
    basis: &PlaneBasis,
) -> RawContourSegments {
    // 1. Closed contours tagged with their mean height, sorted by it.
    let mut entries: Vec<(f32, &[[f32; 3]])> = cg
        .contours
        .iter()
        .enumerate()
        .filter(|(k, c)| c.len() >= 3 && contour_is_closed(cg, *k))
        .map(|(_, c)| (contour_mean_proj(c, basis.v), c.as_slice()))
        .collect();
    if entries.is_empty() {
        return RawContourSegments::default();
    }
    entries.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    // 2. Cluster contours into plane groups by height, then pair the merged
    //    crossings of each group. Islands and holes on one recorded slice share
    //    a group and are never laddered to one another.
    let heights: Vec<f32> = entries.iter().map(|e| e.0).collect();
    let tol = (median_plane_gap(&heights) * 0.25).max(0.1);
    let mut plane_groups: Vec<Vec<&[[f32; 3]]>> = Vec::new();
    let mut group_height: Vec<f32> = Vec::new();
    for (h, contour) in entries {
        match group_height.last() {
            Some(&last) if (h - last).abs() <= tol => {
                plane_groups.last_mut().unwrap().push(contour)
            }
            _ => {
                plane_groups.push(vec![contour]);
                group_height.push(h);
            }
        }
    }
    let groups: Vec<Vec<Rib>> = plane_groups
        .iter()
        .map(|contours| plane_ribs(contours, plane_mm, basis))
        .filter(|ribs| !ribs.is_empty())
        .collect();

    // 3. Ribs (always drawn — recorded geometry).
    let mut solid: Vec<Rib> = Vec::new();
    for ribs in &groups {
        solid.extend_from_slice(ribs);
    }

    // 4. Ladders between adjacent plane groups — dashed, and only when the ribs
    //    actually slant in this view (tilted contours). Flat ribs — an axial
    //    stack, or a tilt about this view's in-plane axis — get no connectors,
    //    which would otherwise be redundant vertical walls. Connect u-overlapping
    //    ribs on matching sides; both directions are deduped so merges (2 → 1)
    //    and splits (1 → 2) are both bridged.
    const RIB_SLANT_MM: f32 = 0.25;
    let ribs_slant = groups
        .iter()
        .flatten()
        .any(|(l, r)| (l[1] - r[1]).abs() > RIB_SLANT_MM);
    let mut dashed: Vec<Rib> = Vec::new();
    if ribs_slant {
        for pair in groups.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            let mut connected: Vec<(usize, usize)> = Vec::new();
            for (ai, ra) in a.iter().enumerate() {
                if let Some(bi) = best_u_overlap(ra, b)
                    && !connected.contains(&(ai, bi))
                {
                    connected.push((ai, bi));
                }
            }
            for (bi, rb) in b.iter().enumerate() {
                if let Some(ai) = best_u_overlap(rb, a)
                    && !connected.contains(&(ai, bi))
                {
                    connected.push((ai, bi));
                }
            }
            for (ai, bi) in connected {
                let (ra, rb) = (a[ai], b[bi]);
                dashed.push((ra.0, rb.0)); // left wall
                dashed.push((ra.1, rb.1)); // right wall
            }
        }
    }

    RawContourSegments {
        solid,
        ghost: Vec::new(),
        dashed,
    }
}

/// Ribs of one recorded plane: the crossings of all its contours, merged,
/// sorted by `u` and paired consecutively (even-odd across the plane). Each
/// contour's crossing count is even (see `contour_crossings_at`), so the merged
/// list is too; a stray final crossing (degenerate input) is dropped.
fn plane_ribs(contours: &[&[[f32; 3]]], plane_mm: f32, basis: &PlaneBasis) -> Vec<Rib> {
    let mut uv: Vec<[f32; 2]> = contours
        .iter()
        .flat_map(|c| contour_crossings_at(c, basis.fixed, plane_mm))
        .map(|p| [dot3(p, basis.u), dot3(p, basis.v)])
        .collect();
    uv.sort_by(|a, b| a[0].partial_cmp(&b[0]).unwrap_or(std::cmp::Ordering::Equal));
    uv.chunks_exact(2).map(|c| (c[0], c[1])).collect()
}

/// Whether contour `k` bounds an area (Contour Geometric Type); a missing
/// entry counts as closed.
fn contour_is_closed(cg: &ContourGeometry, k: usize) -> bool {
    cg.contour_sampling
        .get(k)
        .is_none_or(|meta| meta.geometric_type.is_closed())
}

/// Median gap between distinct plane heights in `heights` (sorted);
/// near-zero gaps (islands on one slice) are ignored. Falls back to 1 mm when
/// there is only a single plane.
fn median_plane_gap(heights: &[f32]) -> f32 {
    let mut gaps: Vec<f32> = heights
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|g| *g > 1e-3)
        .collect();
    if gaps.is_empty() {
        return 1.0;
    }
    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    gaps[gaps.len() / 2]
}

/// Index of the rib in `others` overlapping `r` most in `u`, if any overlaps.
fn best_u_overlap(r: &Rib, others: &[Rib]) -> Option<usize> {
    let (r0, r1) = (r.0[0], r.1[0]);
    let mut best: Option<(f32, usize)> = None;
    for (i, o) in others.iter().enumerate() {
        let overlap = r1.min(o.1[0]) - r0.max(o.0[0]);
        if overlap > 0.0 && best.is_none_or(|(bo, _)| overlap > bo) {
            best = Some((overlap, i));
        }
    }
    best.map(|(_, i)| i)
}

/// Mean projection of a contour's points onto `axis` (mm).
fn contour_mean_proj(contour: &[[f32; 3]], axis: [f32; 3]) -> f32 {
    let sum: f32 = contour.iter().map(|p| dot3(*p, axis)).sum();
    sum / contour.len() as f32
}

/// Points where `contour`'s edges cross the plane `dot(p, axis) == plane_mm`.
///
/// Uses the half-open convention: the plane value belongs to the non-negative
/// side (`d >= 0`), so an edge crosses iff its two endpoints fall on opposite
/// sides of that split. A vertex lying exactly on the plane is then counted by
/// exactly one of its two incident edges (or twice at a true tangent), which
/// keeps the crossing count **even** for any simple polygon. The previous
/// `da * db > 0` skip double-counted on-plane vertices, corrupting the
/// entry/exit pairing downstream.
fn contour_crossings_at(contour: &[[f32; 3]], axis: [f32; 3], plane_mm: f32) -> Vec<[f32; 3]> {
    let n = contour.len();
    let mut out = Vec::new();
    for i in 0..n {
        let a = contour[i];
        let b = contour[(i + 1) % n];
        let da = dot3(a, axis) - plane_mm;
        let db = dot3(b, axis) - plane_mm;
        if (da < 0.0) == (db < 0.0) {
            continue;
        }
        let denom = da - db;
        // Opposite signs guarantee |denom| = |da| + |db|; the guard only avoids
        // a divide-by-~zero when both are vanishingly small (edge in the plane).
        let t = if denom.abs() > 1e-12 { da / denom } else { 0.0 };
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
    use crate::model::{ContourSamplingMetadata, SamplingGeometry, SamplingGeometrySource};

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

    /// Rectangle in x/y whose z rises linearly with x (tilt about the column
    /// axis): z = z_at_x0 at x0, z = z_at_x1 at x1. Its normal deviates from z,
    /// so a stack of these counts as tilted.
    fn tilted_rect_x(
        x0: f32,
        x1: f32,
        y0: f32,
        y1: f32,
        z_at_x0: f32,
        z_at_x1: f32,
    ) -> Vec<[f32; 3]> {
        vec![
            [x0, y0, z_at_x0],
            [x1, y0, z_at_x1],
            [x1, y1, z_at_x1],
            [x0, y1, z_at_x0],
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
        let segs = raw_contour_segments(&cg, Plane::Axial, 14.0, 1.0, &basis);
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
        let segs = raw_contour_segments(&cg, Plane::Axial, 14.0, 1.0, &basis);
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
        let segs = raw_contour_segments(&cg, Plane::Coronal, 25.0, 1.0, &basis);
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
        let segs = raw_contour_segments(&cg, Plane::Axial, 12.0, 1.0, &basis);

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
                .any(|g| g.a[1] < 2.0 - 1e-3 || g.b[1] < 2.0 - 1e-3),
            "ghost must include the y=0 edge below the slab"
        );
    }

    /// Every ghost piece carries the signed distance of both its endpoints from
    /// the displayed plane, which is what the painter shades by. Pieces below
    /// the slab are negative, above positive, and a piece clipped at the slab
    /// boundary starts exactly at ±tol.
    #[test]
    fn ghost_pieces_carry_signed_offsets() {
        // Same tilt as above: z = 10 + y/2, plane at z = 12, tol = 1.
        let cg = contour_geometry(vec![tilted_rect(0.0, 20.0, 0.0, 20.0, 10.0, 20.0)]);
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let segs = raw_contour_segments(&cg, Plane::Axial, 12.0, 1.0, &basis);
        assert!(!segs.ghost.is_empty());

        for g in &segs.ghost {
            // The offset is linear in v (= y here): w = 10 + y/2 − 12.
            for (uv, w) in [(g.a, g.wa), (g.b, g.wb)] {
                let expected = 10.0 + uv[1] * 0.5 - 12.0;
                assert!(
                    (w - expected).abs() < 1e-3,
                    "offset {w} != {expected} at {uv:?}"
                );
            }
            // No ghost piece may straddle the slab — it was clipped there.
            assert!(
                g.wa.min(g.wb) >= 1.0 - 1e-3 || g.wa.max(g.wb) <= -1.0 + 1e-3,
                "ghost piece crosses the slab: {} .. {}",
                g.wa,
                g.wb
            );
        }
        assert!(
            segs.ghost.iter().any(|g| g.wa < -1.0 + 1e-3),
            "some ghost lies below the plane"
        );
        assert!(
            segs.ghost.iter().any(|g| g.wa > 1.0 - 1e-3),
            "some ghost lies above the plane"
        );
        // A clipped remainder begins exactly at the slab boundary.
        assert!(
            segs.ghost
                .iter()
                .any(|g| (g.wa.abs() - 1.0).abs() < 1e-3 || (g.wb.abs() - 1.0).abs() < 1e-3),
            "no ghost piece starts at the slab edge"
        );
    }

    /// A planar contour nowhere near the plane draws nothing at all — no solid,
    /// no ghost.
    #[test]
    fn axial_contour_outside_slab_draws_nothing() {
        let cg = contour_geometry(vec![rect_contour(10.0, 30.0, 20.0, 40.0, 20.0)]);
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let segs = raw_contour_segments(&cg, Plane::Axial, 12.0, 1.0, &basis);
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
        let segs = raw_contour_segments(&cg, Plane::Axial, 14.0, 1.0, &basis);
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
        let segs = raw_contour_segments(&cg, Plane::Sagittal, 10.0, 1.0, &basis);
        assert_eq!(segs.solid.len(), 1, "one rib expected");
        let (a, b) = segs.solid[0];
        let (lo, hi) = if a[0] <= b[0] { (a, b) } else { (b, a) };
        assert!(
            (lo[0] - 0.0).abs() < 1e-3 && (lo[1] - 10.0).abs() < 1e-3,
            "{lo:?}"
        );
        assert!(
            (hi[0] - 20.0).abs() < 1e-3 && (hi[1] - 20.0).abs() < 1e-3,
            "{hi:?}"
        );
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
        let verts = raw_contour_vertices(&cg, Plane::Axial, 12.0, 1.0, &basis);
        assert_eq!(verts.len(), 2, "only the two z=12 vertices are in-slab");
        for v in &verts {
            let p = v.pos;
            assert!((p[2] - 12.0).abs() < 1e-3, "in-slab vertex has z=12: {p:?}");
        }
        // The last stored point (index 4) is in the slab and must be tagged as
        // such; the interior one (index 2) must not.
        assert_eq!(verts[0].kind, RawVertexKind::Interior);
        assert_eq!(verts[1].kind, RawVertexKind::Last);
    }

    /// A planar axial contour tags exactly one first and one last point; every
    /// other recorded point is interior.
    #[test]
    fn axial_vertices_tag_contour_seam() {
        let cg = contour_geometry(vec![
            vec![
                [0.0, 0.0, 10.0],
                [20.0, 0.0, 10.0],
                [20.0, 20.0, 10.0],
                [0.0, 20.0, 10.0],
            ],
            // Second island on the same plane gets its own seam.
            vec![[50.0, 0.0, 10.0], [60.0, 0.0, 10.0], [60.0, 10.0, 10.0]],
        ]);
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let verts = raw_contour_vertices(&cg, Plane::Axial, 10.0, 1.0, &basis);
        assert_eq!(verts.len(), 7);
        let kinds: Vec<RawVertexKind> = verts.iter().map(|v| v.kind).collect();
        assert_eq!(
            kinds,
            vec![
                RawVertexKind::First,
                RawVertexKind::Interior,
                RawVertexKind::Interior,
                RawVertexKind::Last,
                RawVertexKind::First,
                RawVertexKind::Interior,
                RawVertexKind::Last,
            ]
        );
    }

    /// Coronal / sagittal dots are interpolated crossings, not recorded points,
    /// so none of them may claim to be a contour endpoint.
    #[test]
    fn perpendicular_vertices_are_never_endpoints() {
        let cg = contour_geometry(vec![vec![
            [0.0, -10.0, 5.0],
            [20.0, -10.0, 5.0],
            [20.0, 10.0, 5.0],
            [0.0, 10.0, 5.0],
        ]]);
        let basis = PlaneBasis::for_plane(Plane::Coronal, None);
        let verts = raw_contour_vertices(&cg, Plane::Coronal, 0.0, 0.0, &basis);
        assert!(!verts.is_empty(), "the contour crosses y = 0");
        assert!(verts.iter().all(|v| v.kind == RawVertexKind::Interior));
    }

    /// A diamond whose left/right vertices lie exactly on the cutting plane
    /// must produce ONE clean rib spanning the polygon — not the pair of
    /// degenerate zero-length ribs the old `da*db>0` parity bug produced.
    #[test]
    fn coronal_vertex_on_plane_gives_single_rib() {
        // Diamond in x/y at z=5; coronal plane y=0 passes through the (x=0) and
        // (x=20) vertices. Coronal basis: u=x, v=z.
        let cg = contour_geometry(vec![vec![
            [10.0, -10.0, 5.0],
            [20.0, 0.0, 5.0], // exactly on the plane
            [10.0, 10.0, 5.0],
            [0.0, 0.0, 5.0], // exactly on the plane
        ]]);
        let basis = PlaneBasis::for_plane(Plane::Coronal, None);
        let segs = raw_contour_segments(&cg, Plane::Coronal, 0.0, 1.0, &basis);
        assert_eq!(
            segs.solid.len(),
            1,
            "one rib expected, got {:?}",
            segs.solid
        );
        let (a, b) = segs.solid[0];
        let (lo, hi) = if a[0] <= b[0] { (a, b) } else { (b, a) };
        assert!(
            (lo[0] - 0.0).abs() < 1e-3 && (lo[1] - 5.0).abs() < 1e-3,
            "{lo:?}"
        );
        assert!(
            (hi[0] - 20.0).abs() < 1e-3 && (hi[1] - 5.0).abs() < 1e-3,
            "{hi:?}"
        );
    }

    /// Two islands recorded on the same slice must NOT be laddered to each
    /// other (the old index pairing drew a horizontal line between them).
    #[test]
    fn coronal_two_islands_same_plane_not_laddered() {
        let cg = contour_geometry(vec![
            rect_contour(0.0, 20.0, -10.0, 10.0, 5.0),
            rect_contour(40.0, 60.0, -10.0, 10.0, 5.0),
        ]);
        let basis = PlaneBasis::for_plane(Plane::Coronal, None);
        let segs = raw_contour_segments(&cg, Plane::Coronal, 0.0, 1.0, &basis);
        assert_eq!(segs.solid.len(), 2, "just the two ribs, no ladder");
        assert!(segs.dashed.is_empty(), "flat stack has no ladders");
        assert!(
            !segs
                .solid
                .iter()
                .any(|(a, b)| (a[0] < 30.0) != (b[0] < 30.0)),
            "no segment may connect the two islands: {:?}",
            segs.solid
        );
    }

    /// A ring (a contour nested in another on one plane) is cut by a coronal
    /// plane through its centre into two ribs, `[-R, -r]` and `[r, R]` — not
    /// the full span `[-R, R]` drawn over the inner `[-r, r]`.
    #[test]
    fn coronal_cut_through_ring_gives_two_ribs_per_plane() {
        let (big_r, small_r) = (20.0, 10.0);
        let mut contours = Vec::new();
        for z in [0.0, 2.0, 4.0] {
            contours.push(rect_contour(-big_r, big_r, -big_r, big_r, z));
            contours.push(rect_contour(-small_r, small_r, -small_r, small_r, z));
        }
        let cg = contour_geometry(contours);
        let basis = PlaneBasis::for_plane(Plane::Coronal, None);
        let segs = raw_contour_segments(&cg, Plane::Coronal, 0.0, 1.0, &basis);
        assert_eq!(segs.solid.len(), 6, "two ribs per plane: {:?}", segs.solid);
        for (a, b) in &segs.solid {
            let (lo, hi) = (a[0].min(b[0]), a[0].max(b[0]));
            let left = (lo + big_r).abs() < 1e-3 && (hi + small_r).abs() < 1e-3;
            let right = (lo - small_r).abs() < 1e-3 && (hi - big_r).abs() < 1e-3;
            assert!(left || right, "rib [{lo}, {hi}] must be a wall of the ring");
        }
        assert!(segs.dashed.is_empty(), "flat stack has no ladders");
    }

    /// An open contour bounds no area: it neither carves a gap into a rib nor
    /// draws a closing edge in the axial view.
    #[test]
    fn open_contour_is_not_filled_or_closed() {
        use crate::model::ContourGeometricType;
        let mut cg = contour_geometry(vec![
            rect_contour(-20.0, 20.0, -20.0, 20.0, 0.0),
            rect_contour(-10.0, 10.0, -10.0, 10.0, 0.0),
        ]);
        cg.contour_sampling[1].geometric_type = ContourGeometricType::OpenPlanar;

        let cor = PlaneBasis::for_plane(Plane::Coronal, None);
        let segs = raw_contour_segments(&cg, Plane::Coronal, 0.0, 1.0, &cor);
        assert_eq!(segs.solid.len(), 1, "one full rib: {:?}", segs.solid);

        let ax = PlaneBasis::for_plane(Plane::Axial, None);
        let segs = raw_contour_segments(&cg, Plane::Axial, 0.0, 1.0, &ax);
        assert_eq!(segs.solid.len(), 4 + 3, "open square has 3 edges");
    }

    /// An axial (flat) stack draws only ribs — no ladders, even where adjacent
    /// ribs overlap in u. Ladders on flat contours are redundant vertical walls.
    #[test]
    fn coronal_axial_stack_has_no_dashed_ladders() {
        let cg = contour_geometry(vec![
            rect_contour(0.0, 20.0, -10.0, 10.0, 0.0),
            rect_contour(5.0, 25.0, -10.0, 10.0, 4.0),
        ]);
        let basis = PlaneBasis::for_plane(Plane::Coronal, None);
        let segs = raw_contour_segments(&cg, Plane::Coronal, 0.0, 1.0, &basis);
        assert_eq!(segs.solid.len(), 2, "two ribs: {:?}", segs.solid);
        assert!(segs.dashed.is_empty(), "flat stack must have no ladders");
    }

    /// A tilted stack whose adjacent ribs overlap in u gets dashed ladder walls,
    /// each spanning the plane gap and slanted.
    #[test]
    fn coronal_tilted_stack_ladders_are_dashed() {
        let cg = contour_geometry(vec![
            tilted_rect_x(0.0, 20.0, -10.0, 10.0, 0.0, 10.0),
            tilted_rect_x(5.0, 25.0, -10.0, 10.0, 4.0, 14.0),
        ]);
        let basis = PlaneBasis::for_plane(Plane::Coronal, None);
        let segs = raw_contour_segments(&cg, Plane::Coronal, 0.0, 1.0, &basis);
        assert_eq!(segs.solid.len(), 2, "two ribs: {:?}", segs.solid);
        assert_eq!(
            segs.dashed.len(),
            2,
            "two dashed ladder walls: {:?}",
            segs.dashed
        );
        for (a, b) in &segs.dashed {
            assert!(
                (a[1] - b[1]).abs() > 1e-3 && (a[0] - b[0]).abs() > 1e-3,
                "ladder wall must span the gap and slant: {a:?}->{b:?}"
            );
        }
    }

    /// A tilted stack whose ribs don't overlap in u draws no ladder (nothing to
    /// connect), even though the ribs slant.
    #[test]
    fn coronal_tilted_non_overlapping_not_laddered() {
        let cg = contour_geometry(vec![
            tilted_rect_x(0.0, 20.0, -10.0, 10.0, 0.0, 10.0),
            tilted_rect_x(40.0, 60.0, -10.0, 10.0, 8.0, 18.0),
        ]);
        let basis = PlaneBasis::for_plane(Plane::Coronal, None);
        let segs = raw_contour_segments(&cg, Plane::Coronal, 0.0, 1.0, &basis);
        assert_eq!(segs.solid.len(), 2, "two ribs, no ladder: {:?}", segs.solid);
        assert!(segs.dashed.is_empty(), "no u-overlap → no ladder");
    }

    /// A stack tilted about one view's in-plane axis reads FLAT in that view but
    /// slanted in the perpendicular one, so ladders appear only where they carry
    /// the tilt — never on flat (untilted-looking) ribs.
    #[test]
    fn ladders_only_where_ribs_slant() {
        // z = y + c: tilted about the column (x) axis.
        let cg = contour_geometry(vec![
            tilted_rect(0.0, 20.0, -10.0, 10.0, 0.0, 20.0),
            tilted_rect(0.0, 20.0, -10.0, 10.0, 4.0, 24.0),
        ]);

        // Coronal (fixed = row = y): every rib is flat → no ladders, even though
        // the stack is tilted in 3D. This is the untilted-looking case that must
        // NOT draw ladders.
        let cor = PlaneBasis::for_plane(Plane::Coronal, None);
        let cs = raw_contour_segments(&cg, Plane::Coronal, 0.0, 1.0, &cor);
        for (a, b) in &cs.solid {
            assert!(
                (a[1] - b[1]).abs() < 1e-3,
                "coronal rib must be flat: {a:?}-{b:?}"
            );
        }
        assert!(cs.dashed.is_empty(), "flat ribs must not be laddered");

        // Sagittal (fixed = col = x): the same tilt slants the ribs → ladders.
        let sag = PlaneBasis::for_plane(Plane::Sagittal, None);
        let ss = raw_contour_segments(&cg, Plane::Sagittal, 10.0, 1.0, &sag);
        assert!(
            ss.solid.iter().any(|(a, b)| (a[1] - b[1]).abs() > 1.0),
            "sagittal ribs must slant: {:?}",
            ss.solid
        );
        assert!(!ss.dashed.is_empty(), "slanted ribs get dashed ladders");
    }

    /// Auto capture on a dense (0.5 mm) stack under a thick (3 mm) image slice
    /// shows only the nearest recorded plane, where the legacy ½·dz slab piled
    /// several onto one slice.
    #[test]
    fn auto_capture_dense_planes_shows_only_nearest() {
        let dz = 3.0;
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let contours: Vec<_> = (0..7)
            .map(|i| rect_contour(0.0, 10.0, 0.0, 10.0, i as f32 * 0.5))
            .collect();
        let cg = contour_geometry(contours);

        let auto = axial_capture_tolerance_mm(&cg, dz, basis.fixed, ContourCapture::Auto, 1.0);
        assert!((auto - 0.25).abs() < 1e-6, "auto tolerance {auto}");
        let near = raw_contour_segments(&cg, Plane::Axial, 1.0, auto, &basis);
        assert_eq!(near.solid.len(), 4, "only the z=1.0 ring is in range");

        let legacy =
            axial_capture_tolerance_mm(&cg, dz, basis.fixed, ContourCapture::SliceSpacing, 1.0);
        let wide = raw_contour_segments(&cg, Plane::Axial, 1.0, legacy, &basis);
        assert!(
            wide.solid.len() > 4,
            "legacy slab piles up several rings: {}",
            wide.solid.len()
        );
    }

    /// For 1:1 (BRTO) data Auto must equal the legacy ½·dz — unchanged behavior.
    #[test]
    fn auto_capture_matches_legacy_when_gap_equals_dz() {
        let dz = 2.0;
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let contours: Vec<_> = (0..5)
            .map(|i| rect_contour(0.0, 10.0, 0.0, 10.0, i as f32 * 2.0))
            .collect();
        let cg = contour_geometry(contours);
        let auto = axial_capture_tolerance_mm(&cg, dz, basis.fixed, ContourCapture::Auto, 1.0);
        let legacy =
            axial_capture_tolerance_mm(&cg, dz, basis.fixed, ContourCapture::SliceSpacing, 1.0);
        assert!(
            (auto - legacy).abs() < 1e-6 && (auto - 1.0).abs() < 1e-6,
            "auto {auto}"
        );
    }

    /// Auto prefers the declared Source-Pixel-Planes slice spacing when present,
    /// so it works even with a single loaded contour (no gap to measure).
    #[test]
    fn auto_capture_uses_sampling_geometry_spacing() {
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let cg = ContourGeometry {
            sampling_geometry: Some(SamplingGeometry {
                source: SamplingGeometrySource::SourcePixelPlanes,
                image_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
                image_position: Some([0.0, 0.0, 0.0]),
                pixel_spacing: Some((1.0, 1.0)),
                slice_spacing: Some(0.5),
            }),
            contour_sampling: vec![ContourSamplingMetadata::default()],
            contours: vec![rect_contour(0.0, 10.0, 0.0, 10.0, 0.0)],
        };
        let auto = axial_capture_tolerance_mm(&cg, 3.0, basis.fixed, ContourCapture::Auto, 1.0);
        assert!((auto - 0.25).abs() < 1e-6, "auto tolerance {auto}");
    }

    /// Custom mode uses the configured half-width verbatim: a plane 4 mm away is
    /// captured at 5 mm and hidden at 0.5 mm.
    #[test]
    fn custom_capture_respected() {
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let cg = contour_geometry(vec![rect_contour(0.0, 10.0, 0.0, 10.0, 0.0)]);
        let wide = axial_capture_tolerance_mm(&cg, 2.0, basis.fixed, ContourCapture::Custom, 5.0);
        assert!((wide - 5.0).abs() < 1e-6);
        let seen = raw_contour_segments(&cg, Plane::Axial, 4.0, wide, &basis);
        assert_eq!(seen.solid.len(), 4, "plane 4 mm away is within 5 mm");

        let narrow = axial_capture_tolerance_mm(&cg, 2.0, basis.fixed, ContourCapture::Custom, 0.5);
        let hidden = raw_contour_segments(&cg, Plane::Axial, 4.0, narrow, &basis);
        assert!(hidden.solid.is_empty(), "plane 4 mm away is outside 0.5 mm");
    }

    #[test]
    fn ffs_fallback_segments_present_and_mirrored() {
        let cg = contour_geometry(vec![rect_contour(-30.0, -10.0, 20.0, 40.0, -14.0)]);
        let basis = PlaneBasis::for_plane(Plane::Axial, Some(FFS_IOP));
        // cursor.z = 7 slices × dz 2 mm → voxel-grid plane at 14 mm, which the
        // FFS basis maps to patient-local z = −14.
        let cursor = Cursor3D::new(0.0, 0.0, 7.0);
        let geom = VolumeGeometry::uniform((2.0, 1.0, 1.0), 10);
        let segs = fallback_intersect_segments(&cg, Plane::Axial, cursor, &geom, &basis);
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

    /// Plan-76: on a non-uniform image axis the slab of a 3 mm slot next to a
    /// 5 mm slot reaches only half-way to its nearer neighbour, so it never
    /// captures a contour lying closer to that neighbour.
    #[test]
    fn slab_of_a_thin_slot_stays_within_its_own_half_gaps() {
        let geom = VolumeGeometry::from_positions(&[0.0, 5.0, 10.0, 13.0, 16.0], 1.0, 1.0).unwrap();
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        // Slot 2 at 10 mm: 5 mm below, 3 mm above → slab ±1.5 mm.
        let gap = geom.slot_gap_mm(2);
        assert_eq!(gap, 3.0);
        let cg = contour_geometry(vec![
            rect_contour(0.0, 10.0, 0.0, 10.0, 11.4),
            rect_contour(0.0, 10.0, 0.0, 10.0, 11.6),
        ]);
        let tol =
            axial_capture_tolerance_mm(&cg, gap, basis.fixed, ContourCapture::SliceSpacing, 1.0);
        assert_eq!(tol, 1.5);
        let segs = raw_contour_segments(&cg, Plane::Axial, geom.slot_to_mm(2.0), tol, &basis);
        // Only the contour at 11.4 (nearer slot 2 than slot 3 at 13) is shown.
        assert_eq!(segs.solid.len(), 4);
        assert!(segs.solid.iter().all(|(a, _)| a[0] >= 0.0));
        // On a uniform axis the slot gap is the slice spacing: unchanged.
        let uniform = VolumeGeometry::uniform((2.0, 1.0, 1.0), 10);
        assert_eq!(uniform.slot_gap_mm(4), 2.0);
    }

    /// A dense HDSS stack still shows one recorded plane per slot (`Auto`) on a
    /// non-uniform image axis, and is never snapped to a slot.
    #[test]
    fn dense_hdss_stack_on_a_non_uniform_axis_shows_its_nearest_plane() {
        let geom = VolumeGeometry::from_positions(&[0.0, 5.0, 10.0, 13.0], 1.0, 1.0).unwrap();
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let mut cg = contour_geometry(
            (0..30)
                .map(|k| rect_contour(0.0, 10.0, 0.0, 10.0, k as f32 * 0.5))
                .collect(),
        );
        cg.sampling_geometry = Some(SamplingGeometry {
            source: SamplingGeometrySource::SourcePixelPlanes,
            image_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            image_position: Some([0.0; 3]),
            pixel_spacing: Some((1.0, 1.0)),
            slice_spacing: Some(0.5),
        });
        let tol = axial_capture_tolerance_mm(
            &cg,
            geom.slot_gap_mm(3),
            basis.fixed,
            ContourCapture::Auto,
            1.0,
        );
        assert_eq!(tol, 0.25);
        let segs = raw_contour_segments(&cg, Plane::Axial, geom.slot_to_mm(3.0), tol, &basis);
        assert_eq!(segs.solid.len(), 4, "exactly the plane at 13 mm");
    }

    /// The slice spacing of a `ReferencedImage` sampling geometry is a copy of
    /// the image header; the capture uses the measured contour gaps instead.
    #[test]
    fn referenced_image_header_spacing_is_not_trusted() {
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        let mut cg = contour_geometry(vec![
            rect_contour(0.0, 10.0, 0.0, 10.0, 0.0),
            rect_contour(0.0, 10.0, 0.0, 10.0, 3.0),
            rect_contour(0.0, 10.0, 0.0, 10.0, 6.0),
        ]);
        cg.sampling_geometry = Some(SamplingGeometry {
            source: SamplingGeometrySource::ReferencedImage,
            image_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            image_position: Some([0.0; 3]),
            pixel_spacing: Some((1.0, 1.0)),
            // A wrong header: the contours are 3 mm apart.
            slice_spacing: Some(0.5),
        });
        assert_eq!(contour_plane_gap(&cg, basis.fixed), Some(3.0));
    }

    /// BRTO: a contour placed on its referenced slot is drawn whole there and
    /// nowhere else, whatever its slab distance; unreferenced ones keep the slab.
    #[test]
    fn referenced_contours_are_shown_on_their_slot_only() {
        let basis = PlaneBasis::for_plane(Plane::Axial, None);
        // Contour 0 references slot 2 but lies 0.6 mm off it (and nearer the
        // plane of slot 3 under a 0.5 mm slab); contour 1 is unreferenced.
        let cg = contour_geometry(vec![
            rect_contour(0.0, 10.0, 0.0, 10.0, 10.6),
            rect_contour(20.0, 30.0, 0.0, 10.0, 13.0),
        ]);
        let placements = [
            ContourPlacement::OnSlot {
                z: 2,
                distance_mm: 0.6,
            },
            ContourPlacement::Unreferenced,
        ];
        let on = |slot: usize, plane_mm: f32| {
            raw_contour_segments_on(
                &cg,
                Plane::Axial,
                plane_mm,
                0.5,
                &basis,
                Some(AxialSlot {
                    slot,
                    placements: Some(&placements),
                }),
            )
            .solid
            .len()
        };
        assert_eq!(on(2, 10.0), 4, "referenced contour on its own slot");
        assert_eq!(on(3, 13.0), 4, "only the unreferenced one on slot 3");
        assert_eq!(
            raw_contour_vertices_on(
                &cg,
                Plane::Axial,
                10.0,
                0.5,
                &basis,
                Some(AxialSlot {
                    slot: 2,
                    placements: Some(&placements),
                }),
            )
            .len(),
            4
        );
    }
}
